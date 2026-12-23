//! Presentation of the Printers page: layout, painting, **Point at...**, and
//! control inventory all read one laid-out control list, so geometry, drawing,
//! hit-testing, and accessibility stay in lockstep.

use seeddesk_app_documents::printing as doc_printing;
use seeddesk_app_drawing::canvas::Canvas;
use seeddesk_app_drawing::geom::Rect;
use seeddesk_app_drawing::text::{wrap, Align};
use seeddesk_app_drawing::widget::{build_id, Hierarchy, WidgetInspectionPayload, WidgetSource};
use seeddesk_app_drawing::widget_source;
use seeddesk_app_ui::inventory::{self, Interaction, Inventory};
use seeddesk_app_widgets::controls::{button, styled_field_box, FieldStyle, Look};
use seeddesk_app_widgets::number_field::{self, NumberStyle, Part};
use seeddesk_app_widgets::theme::{button_height, field_height};

use crate::pages::printers::app::{self, App, Tab, Target};
use crate::pages::printers::service;
use crate::service_locale as loc;

pub const DEFINITION: WidgetSource = widget_source!(Definition);
pub const DRAW: WidgetSource = widget_source!(Draw);
pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

/// How far every control is moved up from where Printer Control's own window
/// put it: the title band it drew there is the Settings window's heading now.
pub const LIFT: i32 = 50;
pub const WHEEL_ROWS: usize = 3;
/// The button that leaves a printer's own page for the list.
pub const BACK: &str = "Back to printers";

pub fn text_size() -> f32 {
    crate::theme::text_pixels(|t| t.page_printers_text_size)
}
pub fn field_style() -> FieldStyle {
    crate::theme::field(text_size())
}
pub fn number_style() -> NumberStyle {
    NumberStyle::standard().with_field(field_style())
}
pub fn role_row_height() -> i32 {
    crate::theme::spacing(|s| s.page_printers_row_height)
}

pub struct Control {
    pub area: Rect,
    pub label: String,
    pub target: Option<Target>,
}

pub struct Layout {
    pub window: Rect,
    pub controls: Vec<Control>,
}

pub fn discovery_page_size(height: i32) -> usize {
    ((height - 132 - 348 + LIFT) / 44).clamp(1, 3) as usize
}

/// How many printers or jobs one page lists. The pager counts its pages by
/// this too, so the last page it reaches is the last with anything on it.
pub fn list_page_size(height: i32) -> usize {
    ((height - 280 + LIFT) / 50).max(1) as usize
}

impl Layout {
    pub fn target(&self, x: f64, y: f64) -> Option<Target> {
        self.controls
            .iter()
            .rev()
            .find(|c| c.area.holds(x, y))
            .and_then(|c| c.target.clone())
    }

    pub fn copies_layout(&self, app: &App) -> Option<number_field::Layout> {
        let row = self
            .controls
            .iter()
            .find(|c| c.target == Some(Target::Copies))?
            .area;
        Some(copies_field(app, row))
    }
}

/// Computes a text field's box within its row; both drawing and hit-testing read this so clicks
/// land on the rendered text.
pub fn field_box(row: Rect) -> Rect {
    let height = field_height();
    Rect::new(
        row.x + 140,
        row.y + (row.height - height) / 2,
        row.width - 144,
        height,
    )
}

pub fn field_text(row: Rect) -> Rect {
    field_box(row).inset_xy(8, 0)
}

pub fn copies_field(app: &App, row: Rect) -> number_field::Layout {
    number_field::Layout::new(
        field_box(row),
        &app.text,
        &app.copies.format(),
        &number_style(),
    )
}

struct Rows {
    full_width: i32,
    controls: Vec<Control>,
}

impl Rows {
    fn raw(
        &mut self,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        label: impl Into<String>,
        target: Option<Target>,
    ) {
        let area = Rect::new(x, y, width, height);
        let area = match &target {
            Some(Target::Name | Target::Manual | Target::Copies) | None => area,
            Some(_) => Rect::centred_in(area, area.width, button_height()),
        };
        self.controls.push(Control {
            area,
            label: label.into(),
            target,
        });
    }

    fn item(&mut self, x: i32, y: i32, w: i32, h: i32, label: impl Into<String>, target: Target) {
        self.raw(x, y - LIFT, w, h, label, Some(target));
    }

    fn text(&mut self, y: i32, h: i32, label: impl Into<String>) {
        self.raw(24, y - LIFT, self.full_width, h, label, None);
    }

    fn full(&mut self, y: i32, h: i32, label: impl Into<String>, target: Target) {
        self.raw(24, y - LIFT, self.full_width, h, label, Some(target));
    }
}

pub fn compute(app: &App) -> Layout {
    let (w, h) = (app.width, app.height);
    let mut rows = Rows {
        full_width: w - 48,
        controls: Vec::new(),
    };

    let mut tab_x = 24;
    for (label, target) in [
        (loc::text("Printers"), Target::Printers),
        (loc::text("Your jobs"), Target::Jobs),
        (loc::text("Add printer"), Target::AddTab),
        (loc::text("Refresh"), Target::Refresh),
    ] {
        let width = 140.max(app.text.measure(label, text_size()) + 32);
        rows.item(tab_x, 66, width, 34, label, target);
        tab_x += width + 10;
    }

    let page_size = list_page_size(h);
    match app.tab {
        Tab::Printers if app.removing.is_some() => {
            let name = app.removing.as_deref().unwrap_or("");
            rows.text(
                120,
                64,
                loc::format("Remove {value} from this computer?", &[("value", name)]),
            );
            rows.text(
                198,
                88,
                loc::text("This removes the system queue for every account. Jobs still in this queue may be lost. You can add the printer again later."),
            );
            rows.item(
                24,
                310,
                230,
                38,
                loc::text("Keep printer"),
                Target::KeepPrinter,
            );
            rows.item(
                270,
                310,
                300,
                38,
                loc::text("Remove system printer"),
                Target::ConfirmRemove,
            );
        }
        Tab::Printers if app.selected.is_some() => {
            let p = app.selected.as_ref().unwrap();
            rows.text(
                120,
                30,
                format!("{} — {}", p.name, doc_printing::printer_state(p)),
            );
            let paper = doc_printing::paper_label(&app.options.media);
            let sides = doc_printing::sides_label(&app.options.sides).to_owned();
            let color = doc_printing::colour_label(&app.options.color).to_owned();
            let fallback = loc::text("Printer default (no selectable options reported)");
            for (i, label, value, target) in [
                (0, loc::text("Paper"), &paper, Target::Media),
                (1, loc::text("Sides"), &sides, Target::Sides),
                (2, loc::text("Color"), &color, Target::Color),
            ] {
                let shown = if value.is_empty() { fallback } else { value };
                rows.full(
                    154 + i * 40,
                    36,
                    loc::format("{label}: {value}", &[("label", label), ("value", shown)]),
                    target,
                );
            }
            let max_copies = seeddesk_app_services::regional::integer(p.max_copies);
            rows.full(
                274,
                36,
                loc::format(
                    "Copies: {value} (maximum {value2})",
                    &[("value", app.copies.text()), ("value2", &max_copies)],
                ),
                Target::Copies,
            );
            for (x, y, width, key, target) in [
                (24, 320, 260, "Save my preferences", Target::Save),
                (300, 320, 300, "Use as my default printer", Target::Default),
                (24, 366, 260, "Print SeedDesk test page", Target::TestPage),
                (300, 366, 300, "Remove printer…", Target::Remove),
            ] {
                rows.item(x, y, width, 38, loc::text(key), target);
            }
            rows.text(
                416,
                24,
                loc::format(
                    "Accepted document formats: {value}",
                    &[("value", &p.formats.join(", "))],
                ),
            );
            let note = if service::test_page_options(p, &app.options).is_some() {
                "One test page, with the paper and color above. Preferences are per account."
            } else {
                "Test page unavailable: the queue must accept PDF and report a paper size."
            };
            rows.text(442, (h - 538).max(24), loc::text(note));
            // Where the list has its pager, so a narrow window has room too.
            let label = super::text(BACK);
            let width = 200.max(app.text.measure(label, text_size()) + 32);
            rows.raw(24, h - 132, width, 32, label, Some(Target::Back));
        }
        Tab::Printers => {
            let default = app
                .snapshot
                .default
                .as_deref()
                .unwrap_or(loc::text("No default selected"));
            rows.text(
                112,
                32,
                loc::format("Default for your account: {value}", &[("value", default)]),
            );
            for (i, p) in app
                .snapshot
                .printers
                .iter()
                .skip(app.page * page_size)
                .take(page_size)
                .enumerate()
            {
                let label = format!(
                    "{} — {}{}{}",
                    p.name,
                    doc_printing::printer_state(p),
                    if p.accepting {
                        ""
                    } else {
                        loc::text(" · Not accepting jobs")
                    },
                    if app.has_draft(&p.name) {
                        loc::text(" · Unsaved changes")
                    } else {
                        ""
                    },
                );
                rows.full(
                    154 + i as i32 * 50,
                    40,
                    label,
                    Target::Select(p.name.clone()),
                );
            }
        }
        Tab::Jobs => {
            rows.text(
                112,
                32,
                loc::text("CUPS owns accepted jobs. Closing this window leaves them running."),
            );
            for (i, j) in app
                .snapshot
                .jobs
                .iter()
                .skip(app.page * page_size)
                .take(page_size)
                .enumerate()
            {
                let progress = match (j.completed_sheets, j.total_sheets) {
                    (Some(done), Some(total)) if total > 0 => loc::format(
                        " · {done}/{total} sheets",
                        &[("done", &done.to_string()), ("total", &total.to_string())],
                    ),
                    (Some(done), _) => {
                        loc::format(" · {done} sheets printed", &[("done", &done.to_string())])
                    }
                    _ => String::new(),
                };
                // Shows job name then queue, number, and state to distinguish same-named jobs; Hold
                // and Release keep fixed row positions (usable only when state allows) so neither
                // changes meaning.
                let y = 154 + i as i32 * 50;
                let name = if j.name.is_empty() {
                    loc::text("Untitled job")
                } else {
                    j.name.as_str()
                };
                let id = j.id.to_string();
                let state = doc_printing::job_state(j);
                rows.item(
                    24,
                    y,
                    (w - 404).max(0),
                    40,
                    loc::format(
                        "{name} · Job {value} · {value2} · {value3}{progress}",
                        &[
                            ("name", name),
                            ("value", &id),
                            ("value2", &j.destination),
                            ("value3", &state),
                            ("progress", &progress),
                        ],
                    ),
                    Target::JobInfo(j.destination.clone(), j.id),
                );
                rows.item(
                    w - 372,
                    y,
                    96,
                    40,
                    loc::text("Hold"),
                    Target::Hold(j.destination.clone(), j.id),
                );
                rows.item(
                    w - 268,
                    y,
                    98,
                    40,
                    loc::text("Release"),
                    Target::Release(j.destination.clone(), j.id),
                );
                rows.item(
                    w - 162,
                    y,
                    138,
                    40,
                    loc::format("Cancel job {value}", &[("value", &id)]),
                    Target::Cancel(j.destination.clone(), j.id),
                );
            }
        }
        Tab::Add => {
            rows.text(
                114,
                30,
                loc::text(
                    "Add a system queue — other users can use it. Authorization may be required.",
                ),
            );
            rows.full(
                154,
                36,
                loc::format("Queue name: {value}", &[("value", app.name.text())]),
                Target::Name,
            );
            rows.full(
                202,
                36,
                loc::format("Address: {value}", &[("value", app.address.text())]),
                Target::Manual,
            );
            rows.item(
                24,
                252,
                270,
                38,
                loc::text("Discover driverless printers"),
                Target::Discover,
            );
            rows.item(
                312,
                252,
                270,
                38,
                loc::text("Add system printer"),
                Target::Add,
            );
            rows.text(
                304,
                30,
                loc::text("IPP / IPPS and host-provided IPP-over-USB. Legacy queues must already be configured."),
            );
            let page_size = discovery_page_size(h);
            for (i, device) in app
                .discovered
                .iter()
                .skip(app.page * page_size)
                .take(page_size)
                .enumerate()
            {
                let label = if device.model.is_empty() {
                    device.address.clone()
                } else {
                    format!("{} — {}", device.model, device.address)
                };
                rows.full(
                    348 + i as i32 * 44,
                    36,
                    label,
                    Target::Address(device.address.clone()),
                );
            }
        }
    }

    if app.tab != Tab::Printers || app.selected.is_none() {
        rows.raw(
            24,
            h - 132,
            120,
            32,
            loc::text("Previous"),
            Some(Target::Previous),
        );
        rows.raw(154, h - 132, 120, 32, loc::text("Next"), Some(Target::Next));
        // Choices kept for unlisted queues have no row of their own, so ForgetMissing is offered
        // beside the pager only while any exist.
        if app.tab == Tab::Printers && app.missing_drafts().is_some() {
            let label = loc::text("Forget changes for missing printers");
            let width = (app.text.measure(label, text_size()) + 32).min(w - 308);
            rows.raw(284, h - 132, width, 32, label, Some(Target::ForgetMissing));
        }
    }

    // Status has several lines so actionable failures are never ellipsized away.
    rows.raw(24, h - 88, w - 48, 76, app.message.to_string(), None);
    Layout {
        window: Rect::new(0, 0, w, h),
        controls: rows.controls,
    }
}

fn draw_field_label(canvas: &mut Canvas, app: &App, area: Rect, label: &str, enabled: bool) {
    let colour = if enabled {
        crate::theme::text()
    } else {
        crate::theme::muted()
    };
    app.text.draw_in(
        canvas,
        Rect::new(area.x + 8, area.y, 132, area.height),
        Align::Left,
        label,
        text_size(),
        colour,
    );
}

/// The open tab stands out from the others, as the chosen one of any strip.
fn look_of(app: &App, target: &Target) -> Look {
    if target.tab() == Some(app.tab) {
        Look::Primary
    } else {
        Look::Plain
    }
}

pub fn frame(canvas: &mut Canvas, app: &App) {
    canvas.clear(crate::theme::role_background());
    for c in compute(app).controls {
        match c.target.as_ref() {
            Some(target @ (Target::Name | Target::Manual)) => {
                let _control = seeddesk_app_drawing::shown_text::control();
                let (field, label) = if *target == Target::Name {
                    (&app.name, loc::text("Queue name:"))
                } else {
                    (&app.address, loc::text("Address:"))
                };
                draw_field_label(canvas, app, c.area, label, app.enabled(target));
                styled_field_box(
                    canvas,
                    &app.text,
                    field_box(c.area),
                    field_text(c.area),
                    field,
                    app.field == *target && !app.busy(),
                    "",
                    &field_style(),
                );
            }
            Some(Target::Copies) => {
                let _control = seeddesk_app_drawing::shown_text::control();
                let enabled = app.enabled(&Target::Copies);
                draw_field_label(canvas, app, c.area, loc::text("Copies:"), enabled);
                number_field::paint(
                    canvas,
                    &app.text,
                    &copies_field(app, c.area),
                    &app.copies,
                    number_field::Look {
                        enabled,
                        focused: app.copies_has_keys(),
                        hovered: app.copies_hovered,
                        pressed: app.copies_pressed,
                    },
                    &number_style(),
                );
            }
            Some(target) => button(
                canvas,
                &app.text,
                c.area,
                &c.label,
                &crate::theme::button(look_of(app, target), text_size()),
                app.button_state(target),
            ),
            None => {
                let colour = if app.failed && c.area.y >= app.height - 88 {
                    crate::theme::role_text_error()
                } else {
                    crate::theme::text()
                };
                let width = c.area.width - 16;
                let lines = wrap(&app.text, &c.label, width, text_size());
                let last = lines.len().saturating_sub(1);
                for (index, line) in lines.iter().enumerate() {
                    let mut y = c.area.y + 24 * index as i32;
                    if y + 24 > c.area.bottom() {
                        break;
                    }
                    if index == last {
                        // A sentence of one line stands in the middle of its row.
                        y += (c.area.height.min(36) - 24) / 2;
                    }
                    app.text.draw_in(
                        canvas,
                        Rect::new(c.area.x + 8, y, width, 24),
                        Align::Left,
                        line,
                        text_size(),
                        colour,
                    );
                }
            }
        }
    }
}

pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    payload_in(app, &compute(app), x, y)
}

fn payload_in(app: &App, layout: &Layout, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() || !layout.window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        loc::text("Printers"),
        "page",
        false,
        layout.window,
        &[DEFINITION, DRAW],
    );
    if let Some(c) = layout.controls.iter().rev().find(|c| c.area.holds(x, y)) {
        let label = if c.label.is_empty() {
            loc::text("Status")
        } else {
            &c.label
        };
        let role = match c.target.as_ref() {
            Some(Target::Name | Target::Manual) => "text-field",
            Some(Target::Copies) => number_field::ROLE,
            Some(_) => "button",
            None => "text",
        };
        nodes.push_rect(
            label,
            role,
            c.target.is_some(),
            c.area,
            &[DEFINITION, DRAW, HIT_TEST, app::ACTION],
        );
        if c.target == Some(Target::Copies) {
            let number = copies_field(app, c.area);
            for (part, area, label) in [
                (Part::Up, number.up, number_field::UP_LABEL),
                (Part::Down, number.down, number_field::DOWN_LABEL),
            ] {
                if area.holds(x, y) {
                    nodes.push_rect(
                        label,
                        number_field::ARROW_ROLE,
                        app.enabled(&Target::Copies) && app.copies.can_step(part),
                        area,
                        &[number_field::DRAW, HIT_TEST, app::ACTION],
                    );
                }
            }
        }
    }
    nodes.finish(x, y)
}

pub fn inventory(app: &App, max_nodes: u32) -> Inventory {
    let layout = compute(app);
    // The copies field's arrows, which its corner does not reach.
    let arrows = layout.copies_layout(app);
    let points = std::iter::once((1.0, 1.0))
        .chain(
            layout
                .controls
                .iter()
                .map(|c| (f64::from(c.area.x + 1), f64::from(c.area.y + 1))),
        )
        .chain(arrows.iter().flat_map(|number| {
            [number.up, number.down].map(|area| {
                (
                    f64::from(area.x + area.width / 2),
                    f64::from(area.centre_y()),
                )
            })
        }));
    let mut inventory = inventory::collect(
        build_id(),
        max_nodes,
        points,
        |x, y| payload_in(app, &layout, x, y),
        &[],
        |node| {
            if node.role == number_field::ARROW_ROLE {
                for (part, area) in arrows
                    .iter()
                    .flat_map(|n| [(Part::Up, n.up), (Part::Down, n.down)])
                {
                    if seeddesk_app_ui::inventory_is_rect!(node, area) {
                        let f = number_field::arrow_interaction(
                            &app.copies,
                            part,
                            app.enabled(&Target::Copies),
                        );
                        return Interaction {
                            interactive: f.interactive,
                            enabled: f.enabled,
                            supports_press: f.supports_press,
                            focused: f.focused,
                            checked: f.checked,
                            selected: f.selected,
                            expanded: f.expanded,
                        };
                    }
                }
            }
            let target = layout
                .controls
                .iter()
                .find(|c| seeddesk_app_ui::inventory_is_rect!(node, c.area))
                .and_then(|c| c.target.as_ref());
            let enabled = target.is_some_and(|t| app.enabled(t));
            Interaction {
                interactive: node.interactive,
                enabled,
                supports_press: enabled,
                focused: target.and_then(|t| match t {
                    Target::Name | Target::Manual | Target::Copies => Some(t == &app.field),
                    _ => None,
                }),
                selected: target.and_then(|t| t.tab().map(|tab| app.tab == tab)),
                ..Interaction::default()
            }
        },
    );
    for node in &mut inventory.nodes {
        if node.role == "page"
            && node.parent.is_none()
            && seeddesk_app_ui::inventory_is_rect!(node, layout.window)
        {
            node.control_id = Some("printers-page".to_owned());
            node.value = Some(inventory::Value::scope(
                None,
                app.foreground_work().cloned(),
            ));
            continue;
        }
        let target = layout
            .controls
            .iter()
            .find(|c| seeddesk_app_ui::inventory_is_rect!(node, c.area))
            .and_then(|c| c.target.as_ref());
        node.control_id = target
            .and_then(Target::static_control_id)
            .map(str::to_owned)
            .or_else(|| target.and_then(|t| app.control_identity(t)));
        if layout
            .controls
            .last()
            .is_some_and(|c| seeddesk_app_ui::inventory_is_rect!(node, c.area))
        {
            node.control_id = Some("printer-status".to_owned());
        }
        // These IDs name editors, not their mutable labels or nearby
        // discovery results which happen to contain the same address.
        let (identity, value) = match target {
            Some(Target::Name) => ("printer-queue-name", app.name.inventory_value()),
            Some(Target::Manual) => ("printer-address", app.address.inventory_value()),
            Some(Target::Copies) => ("printer-copies", app.copies.inventory_value()),
            _ => continue,
        };
        node.control_id = Some(identity.to_owned());
        node.value = value;
    }
    inventory.bound();
    inventory
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::printers::app::{Key, Target};
    use seeddesk_app_drawing::text::Text;
    use seeddesk_settings_ui::test_support::inspect::{assert_node_text_value, inventory_by_id};
    use seeddesk_settings_ui::test_support::{CTRL, PLAIN, SHIFT};
    use seeddesk_ui::TextFieldKey;
    use std::collections::BTreeMap;

    fn fields(app: &App) -> BTreeMap<String, Interaction> {
        let inventory = super::inventory(app, 128);
        assert!(inventory.nodes_complete);
        let mut fields = BTreeMap::new();
        for node in inventory.nodes {
            if node.role == "text-field" {
                assert_eq!(fields.insert(node.label, node.interaction), None);
            } else {
                assert_eq!(node.interaction.focused, None);
                if node.label.starts_with("Fixture printer — ") {
                    assert_eq!(node.role, "button");
                }
            }
        }
        fields
    }

    #[track_caller]
    fn press(app: &mut App, target: &Target) -> (f64, f64) {
        let area = compute(app)
            .controls
            .into_iter()
            .find(|c| c.target.as_ref() == Some(target))
            .expect("the actual control is visible")
            .area;
        let point = (f64::from(area.x + 8), f64::from(area.y + 8));
        app.pointer_moved(point.0, point.1);
        app.press(point.0, point.1);
        point
    }

    #[track_caller]
    fn click(app: &mut App, target: &Target) {
        let (x, y) = press(app, target);
        app.release(x, y);
    }

    fn type_str(app: &mut App, text: &str) {
        app.key(Key::Character, PLAIN, Some(text));
    }

    #[track_caller]
    fn editor(app: &App, identity: &str) -> inventory::Node {
        let node = inventory_by_id(&super::inventory(app, 128), identity).clone();
        assert_eq!(node.role, "text-field");
        node
    }

    #[track_caller]
    fn value(app: &App, identity: &str, text: &str, anchor: usize, cursor: usize) {
        assert_node_text_value(&editor(app, identity), text, anchor, cursor);
    }

    #[test]
    fn inventory_editor_identity_survives_typing_selection_and_discovery_changes() {
        let mut app = App::empty(Text::new().unwrap());
        click(&mut app, &Target::AddTab);
        let original_name = editor(&app, "printer-queue-name");
        let original_address = editor(&app, "printer-address");
        value(&app, "printer-queue-name", "", 0, 0);
        value(&app, "printer-address", "", 0, 0);

        // A pending press has not transferred keyboard ownership. The
        // distinct editor values must describe the real receiver of the key.
        let (x, y) = press(&mut app, &Target::Name);
        type_str(&mut app, "é文");
        value(&app, "printer-queue-name", "", 0, 0);
        value(&app, "printer-address", "é文", 5, 5);
        app.release(x, y);
        type_str(&mut app, "印刷");
        value(&app, "printer-queue-name", "印刷", 6, 6);
        assert_ne!(
            editor(&app, "printer-queue-name").label,
            original_name.label
        );
        app.key(Key::Field(TextFieldKey::Left), SHIFT, None);
        value(&app, "printer-queue-name", "印刷", 6, 3);
        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        value(&app, "printer-queue-name", "印刷", 0, 6);

        app.key(Key::Tab(false), PLAIN, None);
        assert_eq!(
            editor(&app, "printer-queue-name").interaction.focused,
            Some(false)
        );
        assert_eq!(
            editor(&app, "printer-address").interaction.focused,
            Some(true)
        );
        value(&app, "printer-queue-name", "印刷", 0, 6);
        app.key(Key::Field(TextFieldKey::SelectAll), CTRL, None);
        value(&app, "printer-address", "é文", 0, 5);
        type_str(&mut app, "ipp://manual/print");
        value(&app, "printer-address", "ipp://manual/print", 18, 18);
        assert_ne!(
            editor(&app, "printer-address").label,
            original_address.label
        );

        let address = "ipp://fixture/print";
        app.discovered.push(seeddesk_printing::Device {
            model: "Fixture printer".into(),
            address: address.into(),
        });
        click(&mut app, &Target::Address(address.into()));
        value(
            &app,
            "printer-address",
            address,
            address.len(),
            address.len(),
        );
        let inventory = super::inventory(&app, 128);
        let discovered = inventory
            .nodes
            .iter()
            .find(|node| node.label.starts_with("Fixture printer — "))
            .expect("the discovered printer remains a separate control");
        assert_eq!(discovered.role, "button");
        assert!(discovered.control_id.is_none() && discovered.value.is_none());

        click(&mut app, &Target::Jobs);
        let hidden = super::inventory(&app, 128);
        assert!(hidden.nodes_complete);
        assert!(hidden.nodes.iter().all(|node| {
            let editor = matches!(
                node.control_id.as_deref(),
                Some("printer-queue-name" | "printer-address")
            );
            !editor
                && (node.role == "page" || node.value.is_none())
                && node.interaction.focused.is_none()
        }));
        type_str(&mut app, "ignored");
        assert_eq!(app.name.text(), "印刷");
        assert_eq!(app.address.text(), address);

        click(&mut app, &Target::AddTab);
        let _reply = app.hold_work_for_test();
        type_str(&mut app, "blocked");
        value(
            &app,
            "printer-address",
            address,
            address.len(),
            address.len(),
        );
        assert!(!editor(&app, "printer-address").interaction.enabled);
        assert!(!editor(&app, "printer-queue-name").interaction.enabled);
    }

    #[test]
    fn inventory_fields_follow_release_and_tab_input_ownership() {
        let mut app = App::empty(Text::new().unwrap());
        click(&mut app, &Target::AddTab);
        app.discovered.push(seeddesk_printing::Device {
            model: "Fixture printer".into(),
            address: "ipp://fixture/ipp/print".into(),
        });
        let initial = fields(&app);
        assert_eq!(initial.len(), 2);
        assert_eq!(initial["Queue name:"].focused, Some(false));
        assert_eq!(initial["Address:"].focused, Some(true));
        for state in initial.values() {
            assert!(state.interactive && state.enabled && state.supports_press);
        }

        let (x, y) = press(&mut app, &Target::Name);
        type_str(&mut app, "early");
        assert_eq!(app.name.text(), "");
        assert_eq!(app.address.text(), "early");
        let held = fields(&app);
        assert_eq!(held["Queue name:"].focused, Some(false));
        assert_eq!(held["Address: early"].focused, Some(true));
        app.release(x, y);
        let released = fields(&app);
        assert_eq!(released["Queue name:"].focused, Some(true));
        assert_eq!(released["Address: early"].focused, Some(false));
        type_str(&mut app, "Desk");
        assert_eq!(app.name.text(), "Desk");
        assert_eq!(app.address.text(), "early");
        assert_eq!(fields(&app)["Queue name: Desk"].focused, Some(true));

        app.key(Key::Tab(false), PLAIN, None);
        let manual = fields(&app);
        assert_eq!(manual["Queue name: Desk"].focused, Some(false));
        assert_eq!(manual["Address: early"].focused, Some(true));
        type_str(&mut app, "-manual");
        assert_eq!(app.name.text(), "Desk");
        assert_eq!(app.address.text(), "early-manual");
        app.key(Key::Tab(false), PLAIN, None);
        type_str(&mut app, "-name");
        assert_eq!(app.name.text(), "Desk-name");
        assert_eq!(app.address.text(), "early-manual");
        let name = fields(&app);
        assert_eq!(name["Queue name: Desk-name"].focused, Some(true));
        assert_eq!(name["Address: early-manual"].focused, Some(false));

        let _reply = app.hold_work_for_test();
        let busy = fields(&app);
        assert_eq!(busy["Queue name: Desk-name"].focused, Some(true));
        assert_eq!(busy["Address: early-manual"].focused, Some(false));
        for state in busy.values() {
            assert!(state.interactive && !state.enabled && !state.supports_press);
        }
        type_str(&mut app, "blocked");
        assert_eq!(app.name.text(), "Desk-name");
        assert_eq!(app.address.text(), "early-manual");
    }

    #[test]
    fn inventory_page_selection_and_status_follow_actual_consumer_state() {
        let mut app = App::empty(Text::new().unwrap());
        let pages = |app: &App| {
            super::inventory(app, 128)
                .nodes
                .into_iter()
                .filter_map(|node| {
                    let selected = node.interaction.selected?;
                    Some((node.control_id.unwrap(), selected))
                })
                .collect::<BTreeMap<_, _>>()
        };
        let initial = pages(&app);
        assert_eq!(initial.len(), 3);
        assert!(initial["printer-tab-printers"]);
        assert!(!initial["printer-tab-jobs"]);
        assert!(!initial["printer-tab-add"]);
        let (x, y) = press(&mut app, &Target::Jobs);
        assert_eq!(pages(&app), initial, "press has not selected the page");
        app.release(x, y);
        let jobs = pages(&app);
        assert!(!jobs["printer-tab-printers"]);
        assert!(jobs["printer-tab-jobs"]);
        assert!(!jobs["printer-tab-add"]);
        let status = |app: &App| {
            super::inventory(app, 128)
                .nodes
                .into_iter()
                .find(|node| node.control_id.as_deref() == Some("printer-status"))
                .unwrap()
        };
        let before = status(&app);
        app.message = "Printing is unavailable".into();
        let after = status(&app);
        assert_eq!(before.control_id, after.control_id);
        assert_eq!(after.label, app.message.as_str());
        assert_ne!(before.label, after.label);
        assert_eq!(after.role, "text");
        assert!(!after.interaction.supports_press);
        assert_eq!(pages(&app), jobs);
    }
}

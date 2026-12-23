//! **Point at...** and the control inventory of one form.

use crate::form::{App, RowKind, DEFINITION};
use crate::paint;
use crate::shared::{
    combobox, date_picker,
    geom::Rect,
    number_field::{self, Part},
    widget::{build_id, Hierarchy, WidgetInspectionPayload},
};
pub fn payload(app: &App, x: f64, y: f64) -> Option<WidgetInspectionPayload> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let window = Rect::new(0, 0, app.width, app.height);
    if !window.holds(x, y) {
        return None;
    }
    let mut nodes = Hierarchy::new();
    nodes.push_rect(
        &app.view.title,
        app.style.role(),
        false,
        window,
        &[DEFINITION, paint::DRAW],
    );
    if let Some(question) = app.leaving.question() {
        question.inspect(&mut nodes, x, y);
        return nodes.finish(x, y);
    }
    if let Some((picker, layout)) = app.open_picker() {
        if picker.inspect(&mut nodes, &layout, x, y) {
            return nodes.finish(x, y);
        }
    }
    if let Some((dropdown, _, list)) = app.open_dropdown() {
        let frame = Rect::from(list.frame);
        if frame.holds(x, y) {
            let label = app
                .dropdown
                .as_ref()
                .and_then(|(id, _)| app.view.rows.iter().find(|row| &row.id == id))
                .map_or("", |row| row.label.as_str());
            nodes.push_rect(
                label,
                "menu",
                false,
                frame,
                &[DEFINITION, combobox::LIST_DRAW],
            );
            if let Some((index, row)) = list
                .option_at(x, y)
                .and_then(|index| Some((index, combobox::option(&list, index)?)))
            {
                nodes.push_rect(
                    dropdown.options[index].label.as_str(),
                    "menuitem",
                    true,
                    row,
                    &[combobox::LIST_DRAW, App::HIT_TEST, App::ACTION],
                );
            }
            return nodes.finish(x, y);
        }
    }
    if let Some((index, rect)) = app.row_at(x, y) {
        let row = &app.view.rows[index];
        let sources: &[_] = if matches!(row.kind, RowKind::Dropdown(_)) {
            &[
                DEFINITION,
                paint::DRAW,
                combobox::FIELD_DRAW,
                App::HIT_TEST,
                App::ACTION,
            ]
        } else {
            &[DEFINITION, paint::DRAW, App::HIT_TEST, App::ACTION]
        };
        nodes.push_rect(
            &row.label,
            app.role(index),
            app.enabled(row) && row.kind.control(),
            app.visible_rect(rect),
            sources,
        );
        let arrow = app
            .number_layout(row, rect)
            .and_then(|layout| match layout.hit(x, y) {
                Some(Part::Up) => Some((number_field::UP_LABEL, layout.up)),
                Some(Part::Down) => Some((number_field::DOWN_LABEL, layout.down)),
                _ => None,
            });
        if let Some((label, area)) = arrow {
            nodes.push_rect(
                label,
                number_field::ARROW_ROLE,
                app.enabled(row),
                app.visible_rect(area),
                &[number_field::DRAW, App::HIT_TEST, App::ACTION],
            );
        }
        if let (Some(button), RowKind::Picker(picker)) = (app.picker_button(index, rect), &row.kind)
        {
            let words = picker.words.clone().unwrap_or_default();
            let button = app.visible_rect(button);
            date_picker::inspect_button(&mut nodes, button, picker.kind, &words, x, y);
        }
    }
    if let Some((rect, _)) = app.notice_layout() {
        if rect.holds(x, y) {
            nodes.push_rect(
                app.notice_text().unwrap_or_default(),
                "status",
                false,
                rect,
                &[DEFINITION, paint::DRAW],
            );
        }
    }
    nodes.finish(x, y)
}
pub fn inventory(app: &App, max_nodes: u32) -> seeddesk_app_ui::inventory::Inventory {
    let layout = app.layout();
    let mut points = vec![(1.0, 1.0)];
    if let Some(placed) = app
        .leaving
        .question()
        .and_then(|question| question.placed())
    {
        points.extend(
            placed
                .areas()
                .map(|r| (f64::from(r.x + r.width / 2), f64::from(r.y + r.height / 2))),
        );
    }
    if let Some((r, _)) = app.notice_layout() {
        points.push((f64::from(r.x + 1), f64::from(r.y + 1)));
    }
    points.extend(
        layout
            .iter()
            .map(|(_, r)| app.visible_rect(*r))
            .map(|r| (f64::from(r.x + r.width / 2), f64::from(r.y + r.height / 2))),
    );
    points.extend(layout.iter().filter_map(|(index, rect)| {
        app.picker_button(*index, *rect)
            .map(|button| app.visible_rect(button))
            .filter(|button| !button.is_empty())
            .map(|button| (f64::from(button.centre_x()), f64::from(button.centre_y())))
    }));
    if let Some((picker, layout)) = app.open_picker() {
        points.extend(picker.probes(&layout));
    }
    let open_list = app.open_dropdown().map(|(_, _, list)| list);
    if let Some(list) = &open_list {
        let frame = Rect::from(list.frame);
        points.push((f64::from(frame.x + 1), f64::from(frame.y + 1)));
        points.extend(list.shown().map(|(_, row)| {
            let row = Rect::from(row);
            (f64::from(row.centre_x()), f64::from(row.centre_y()))
        }));
    }
    let mut inventory = seeddesk_app_ui::inventory::collect(
        build_id(),
        max_nodes,
        points,
        |x, y| payload(app, x, y),
        &[],
        |node| {
            let mut interaction = node.interaction();
            if let Some((index, _)) = layout.iter().find(|(index, rect)| {
                let rect = app.visible_rect(*rect);
                app.view.rows[*index].kind.control()
                    && node.is_rect(rect.x, rect.y, rect.width, rect.height)
            }) {
                let row = &app.view.rows[*index];
                interaction.focused = Some(app.focus.as_ref() == Some(&row.id));
                if matches!(row.kind, RowKind::Dropdown(_)) {
                    interaction.expanded = Some(app.dropdown_open_on(&row.id));
                }
            }
            if node.role == "menuitem" {
                if let (Some(list), Some((dropdown, _, _))) = (&open_list, app.open_dropdown()) {
                    for (option, row) in list.shown() {
                        if node.is_rect(row.x, row.y, row.width, row.height) {
                            interaction.selected = Some(dropdown.chosen == Some(option));
                        }
                    }
                }
            }
            interaction
        },
    );
    for node in &mut inventory.nodes {
        let Some((index, _)) = layout.iter().find(|(index, rect)| {
            node.role == app.role(*index)
                && seeddesk_app_ui::inventory_is_rect!(node, app.visible_rect(*rect))
        }) else {
            continue;
        };
        let row = &app.view.rows[*index];
        if row.personal {
            node.interaction.supports_press = false;
        }
        // The model's row identity is independent of its translated label,
        // current value and operation-specific action_id. Only visible rows
        // supply editor state; the real Field suppresses secret values.
        if row.id.is_empty()
            || row.id.len() > 128
            || row.id.chars().any(char::is_control)
            || app
                .view
                .rows
                .iter()
                .filter(|other| other.id == row.id)
                .count()
                != 1
        {
            continue;
        }
        node.control_id = Some(row.id.clone());
        if let RowKind::Choice(chosen) | RowKind::Check(chosen) = row.kind {
            node.interaction.checked = Some(chosen);
        }
        if row.kind.is_field() {
            node.value = app
                .fields
                .get(&row.id)
                .and_then(|field| field.inventory_value());
        }
        if let RowKind::Dropdown(dropdown) = &row.kind {
            let (words, answer) = dropdown.shown();
            node.value = answer.then(|| seeddesk_app_ui::inventory::Value::text(words, None));
        }
        if matches!(row.kind, RowKind::Number(_)) {
            node.value = app
                .numbers
                .get(&row.id)
                .and_then(|number| number.inventory_value());
        }
    }
    inventory.bound();
    inventory
}

/// Current owner facts for magnification. This follows the row identity the
/// model actually routes keys to; it never queries a diagnostic inventory.
pub fn focus_geometry(app: &App) -> Option<seeddesk_ui::accessibility::geometry::FocusGeometry> {
    use seeddesk_ui::accessibility::geometry::FocusGeometry;
    use seeddesk_ui::composition::CursorRectangle;
    let geometry = |target: String, area: Rect| {
        FocusGeometry::visible(
            target,
            CursorRectangle {
                x: area.x,
                y: area.y,
                width: area.width,
                height: area.height,
            },
        )
    };
    if let Some(question) = app.leaving.question() {
        let area = *question.placed()?.buttons.get(question.focused())?;
        return Some(geometry(
            format!("question-choice-{}", question.focused()),
            area,
        ));
    }
    if let Some((id, picker)) = app.picker.as_ref() {
        use crate::shared::date_picker::{Part, Target};
        let target = match picker.part() {
            Part::Days => Target::Day(picker.focus()),
            Part::Today => Target::Today,
            Part::Unit(unit) => Target::Unit(unit),
        };
        let identity = format!("picker-{id}-{target:?}");
        return Some(
            match app
                .open_picker()
                .and_then(|(_, layout)| layout.area(target))
            {
                Some(area) => geometry(identity, area),
                None => FocusGeometry::offscreen(identity),
            },
        );
    }
    if let (Some((id, open)), Some((_, _, list))) = (app.dropdown.as_ref(), app.open_dropdown()) {
        let identity = format!("dropdown-{id}-{}", open.highlighted());
        return Some(match combobox::option(&list, open.highlighted()) {
            Some(area) => geometry(identity, area),
            None => FocusGeometry::offscreen(identity),
        });
    }
    let target = app.focus.as_ref()?;
    if !app
        .view
        .rows
        .iter()
        .any(|row| &row.id == target && row.kind.control())
    {
        return Some(FocusGeometry::default());
    }
    let area = app
        .layout()
        .into_iter()
        .find(|(index, _)| &app.view.rows[*index].id == target)
        .map(|(_, area)| app.visible_rect(area));
    match area.filter(|area| area.width > 0 && area.height > 0) {
        Some(area) => Some(geometry(target.clone(), area)),
        None => Some(FocusGeometry::offscreen(target.clone())),
    }
}

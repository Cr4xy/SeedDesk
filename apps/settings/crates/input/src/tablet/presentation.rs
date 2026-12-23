//! Prepared controls and action bindings. A painter needs no device policy.
use super::{
    locale::{format, text},
    model::{Action, Change, Notice, PageModel, Target},
    service::{Area, Button, Device, Output, Pressure},
};
use seeddesk_control_ui::{DropdownOption, Row, View};
use seeddesk_locale::Language;
use std::collections::BTreeMap;

fn binding(target: Target, operation: &str) -> String {
    format!("tablet:{}:{}:{operation}", target.serial, target.device)
}
fn bound(row: Row, target: Target, operation: &str) -> Row {
    row.with_action(binding(target, operation))
}
pub const NUMBERS: [&str; 5] = ["area-x", "area-y", "area-width", "area-height", "pressure"];

/// A number field's row, scoped to its tablet's connection: what is typed for
/// one tablet stays that tablet's, and another tablet's Apply never reads it.
/// The inventory serial is left out, so a refresh keeps the draft.
pub fn number_id(device: u64, name: &str) -> String {
    format!("tablet-{device}-{name}")
}

pub fn number_of(id: &str) -> Option<(u64, &'static str)> {
    let rest = id.strip_prefix("tablet-")?;
    let (device, name) = rest.split_once('-')?;
    let name = NUMBERS.into_iter().find(|known| *known == name)?;
    Some((device.parse().ok()?, name))
}

pub fn current_numbers(device: &Device) -> Vec<(&'static str, i64)> {
    let count = |value: f64| (value * 100.0).round() as i64;
    let mut numbers = Vec::new();
    if let Some(area) = device.current.active_area {
        numbers.extend([
            ("area-x", count(area.x)),
            ("area-y", count(area.y)),
            ("area-width", count(area.width)),
            ("area-height", count(area.height)),
        ]);
    }
    if let Some(pressure) = device.current.pressure_curve {
        numbers.push(("pressure", count(pressure.gamma)));
    }
    numbers
}

/// Typed but not applied: each tablet's number fields as last typed, by
/// connection and field name.
pub type Drafts = BTreeMap<(u64, &'static str), String>;

fn number(
    device: &Device,
    name: &'static str,
    label: &str,
    value: f64,
    bounds: (i64, i64),
    enabled: bool,
    drafts: &Drafts,
) -> Row {
    let value = drafts
        .get(&(device.device, name))
        .and_then(|text| text.trim().parse().ok())
        .unwrap_or((value * 100.0).round() as i64);
    let mut row = Row::number(&number_id(device.device, name), label, value, bounds, "%");
    row.enabled = enabled;
    row
}
/// What one of a pen's buttons does, as a list of everything it can do. Each
/// answer is bound to the tablet shown, as a pressed row is.
fn button_row(
    device: &Device,
    target: Target,
    buttons: &[Button],
    (from, label): (u32, &str),
    language: Language,
    enabled: bool,
) -> Row {
    let current = buttons
        .iter()
        .find(|button| button.from == from)
        .map_or(Some(from), |button| button.to);
    let answers = [
        ("identity", Some(from)),
        ("disabled", None),
        ("primary", Some(272)),
        ("secondary", Some(273)),
        ("middle", Some(274)),
    ];
    let options = answers
        .iter()
        .map(|(key, to)| {
            let to = to.map_or("off".into(), |code| code.to_string());
            DropdownOption::new(
                binding(target, &format!("button:{from}:{to}")),
                text(language, key),
            )
        })
        .collect();
    Row::dropdown(
        &format!("tablet-{}-button-{from}", device.device),
        text(language, label),
        options,
        answers.iter().position(|(_, to)| *to == current),
        enabled,
    )
    .with_placeholder(text(language, "other_button"))
}
/// The tablet's drawing surface, when it says how large it is.
fn size_row(device: &Device, language: Language) -> Option<Row> {
    let size = device.size_mm?;
    let usable = |side: f64| side.is_finite() && side > 0.0;
    if !usable(size.x) || !usable(size.y) {
        return None;
    }
    let side = |value: f64| seeddesk_app_services::regional::decimal(value, 0);
    Some(Row::text(
        "tablet-size",
        format(
            language,
            "size",
            &[("width", &side(size.x)), ("height", &side(size.y))],
        ),
    ))
}
/// The row id is stable for focus, while action_id captures the shown target.
pub fn view(model: &PageModel, language: Language, drafts: &Drafts) -> View {
    let tr = |key| text(language, key);
    let mut rows = vec![
        Row::text("tablet-scope", tr("scope")),
        Row::button("tablet-refresh", tr("refresh"), !model.busy()),
    ];
    if !model.read && model.notice.is_none() {
        rows.push(Row::text("tablet-status", tr("loading")));
    }
    for device in &model.inventory.devices {
        rows.push(
            Row::choice(
                format!("tablet-device-{}", device.device),
                &device.name,
                model.selected == Some(device.device),
                true,
            )
            .with_action(format!("tablet-select-{}", device.device)),
        );
    }
    if model.inventory.truncated {
        rows.push(Row::text("tablet-incomplete", tr("incomplete")));
    }
    if let (Some(device), Some(target)) = (model.selected(), model.target()) {
        let available = device.problem.is_none() && !model.inventory.truncated;
        rows.push(Row::text(
            "tablet-association",
            tr(if device.association == "serial" {
                "serial"
            } else {
                "connection"
            }),
        ));
        rows.extend(size_row(device, language));
        if !available {
            rows.push(Row::text(
                "tablet-problem",
                tr(match device.problem_code.as_deref() {
                    Some("identity_missing") => "identity_missing",
                    Some("identity_duplicate") => "identity_duplicate",
                    Some("incomplete") => "incomplete",
                    Some("hardware_problem") => "hardware_problem",
                    _ => "unavailable",
                }),
            ));
        }
        rows.push(Row::heading("tablet-output", tr("output")));
        if device.defaults.output.is_none() {
            rows.push(Row::text("tablet-output-unsupported", tr("unsupported")));
        }
        for (operation, label, output) in [
            (
                "output-auto".to_owned(),
                tr("automatic").to_owned(),
                Output::Automatic,
            ),
            (
                "output-desktop".to_owned(),
                tr("desktop").to_owned(),
                Output::Desktop,
            ),
        ]
        .into_iter()
        .chain(model.inventory.outputs.iter().map(|name| {
            (
                format!("output-display:{name}"),
                name.clone(),
                Output::Display { name: name.clone() },
            )
        })) {
            rows.push(bound(
                Row::choice(
                    format!("tablet-{operation}"),
                    label,
                    device.current.output.as_ref() == Some(&output),
                    available && device.defaults.output.is_some(),
                ),
                target,
                &operation,
            ));
        }
        if matches!(&device.current.output, Some(Output::Display { name }) if !model.inventory.outputs.contains(name))
        {
            rows.push(Row::text(
                "tablet-output-missing",
                tr("disconnected_output"),
            ));
        }
        rows.push(Row::heading("tablet-area", tr("area")));
        if let Some(area) = device.current.active_area {
            for (name, key, value, low) in [
                ("area-x", "x", area.x, 0),
                ("area-y", "y", area.y, 0),
                ("area-width", "width", area.width, 1),
                ("area-height", "height", area.height, 1),
            ] {
                rows.push(number(
                    device,
                    name,
                    tr(key),
                    value,
                    (low, 100),
                    available,
                    drafts,
                ));
            }
            rows.push(bound(
                Row::button("tablet-apply-area", tr("apply_area"), available),
                target,
                "area",
            ));
        } else {
            rows.push(Row::text("tablet-area-unsupported", tr("unsupported")));
        }
        if let Some(aspect) = device.current.preserve_aspect {
            rows.push(bound(
                Row::check("tablet-aspect", tr("aspect"), aspect, available),
                target,
                if aspect { "aspect-off" } else { "aspect-on" },
            ));
        } else {
            rows.push(Row::heading("tablet-aspect", tr("aspect")));
            rows.push(Row::text("tablet-aspect-unsupported", tr("unsupported")));
        }
        rows.push(Row::heading("tablet-pressure", tr("pressure")));
        if let Some(pressure) = device.current.pressure_curve {
            rows.push(number(
                device,
                "pressure",
                tr("pressure"),
                pressure.gamma,
                (10, 1000),
                available,
                drafts,
            ));
            rows.push(Row::text("tablet-pressure-help", tr("pressure_help")));
            rows.push(bound(
                Row::button("tablet-apply-pressure", tr("apply_pressure"), available),
                target,
                "pressure",
            ));
        } else {
            rows.push(Row::text("tablet-pressure-unsupported", tr("unsupported")));
        }
        rows.push(Row::heading("tablet-buttons", tr("buttons")));
        if let Some(buttons) = &device.current.buttons {
            for button in [(331, "first_button"), (332, "second_button")] {
                rows.push(button_row(
                    device, target, buttons, button, language, available,
                ));
            }
        } else {
            rows.push(Row::text("tablet-buttons-unsupported", tr("unsupported")));
        }
        rows.push(bound(
            Row::button("tablet-reset", tr("reset"), available),
            target,
            "reset",
        ));
        let mut tools = model
            .inventory
            .tools
            .iter()
            .filter(|tool| tool.device == device.device)
            .peekable();
        if tools.peek().is_some() {
            rows.push(Row::heading("tablet-tools", tr("tools")));
        }
        for tool in tools {
            let kind = match tool.kind.as_str() {
                "pen" => "pen",
                "eraser" => "eraser",
                "brush" => "brush",
                "pencil" => "pencil",
                "airbrush" => "airbrush",
                "mouse" => "mouse",
                "lens" => "lens",
                "totem" => "totem",
                _ => "unknown",
            };
            rows.push(Row::text(&format!("tablet-tool-{}", tool.tool), tr(kind)));
            for (axis, supported) in [
                ("pressure_axis", tool.capabilities.pressure),
                ("distance_axis", tool.capabilities.distance),
                ("tilt_axis", tool.capabilities.tilt),
                ("rotation_axis", tool.capabilities.rotation),
                ("slider_axis", tool.capabilities.slider),
                ("wheel_axis", tool.capabilities.wheel),
            ] {
                rows.push(Row::text(
                    &format!("tablet-tool-{}-{axis}", tool.tool),
                    format!(
                        "{}: {}",
                        tr(axis),
                        tr(if supported { "on" } else { "unsupported" })
                    ),
                ));
            }
        }
    } else if model.read {
        rows.push(Row::text("tablet-empty", tr("empty")));
    }
    // The notice band is for what went wrong. A save that worked is said
    // below everything else, so no control moves when it appears.
    let notice = match &model.notice {
        None => None,
        Some(Notice::Saved) => {
            rows.push(Row::text("tablet-status", tr("saved")));
            None
        }
        Some(Notice::Unconfirmed) => Some("unconfirmed"),
        Some(Notice::Unreachable) => Some("unreachable"),
        Some(Notice::Incompatible) => Some("incompatible"),
        Some(Notice::Refused) => Some("refused"),
        Some(Notice::Removed) => Some("removed"),
        Some(Notice::Stale) => Some("stale"),
        Some(Notice::Failed) => Some("failed"),
        Some(Notice::RollbackFailed) => Some("rollback_failed"),
        Some(Notice::Unsaved) => Some("unsaved"),
        Some(Notice::RestoreFailed) => Some("restore_failed"),
    }
    .map(|key| tr(key).to_owned());
    View {
        title: tr("title").into(),
        rows,
        notice,
    }
}

/// What saving one tablet's drafts asks of it: its active area, from its
/// drafts with its own current values for the fields not typed, and its
/// pressure response. Refused as an Apply of the same numbers is.
pub fn draft_changes(device: &Device, drafts: &Drafts) -> Result<Vec<Change>, &'static str> {
    let mut fields = BTreeMap::new();
    for (name, value) in current_numbers(device) {
        let text = drafts
            .get(&(device.device, name))
            .cloned()
            .unwrap_or_else(|| value.to_string());
        fields.insert(number_id(device.device, name), text);
    }
    let typed = |names: &[&str]| {
        names
            .iter()
            .any(|name| drafts.contains_key(&(device.device, *name)))
    };
    let mut changes = Vec::new();
    for (operation, names) in [
        (
            "area",
            &["area-x", "area-y", "area-width", "area-height"][..],
        ),
        ("pressure", &["pressure"][..]),
    ] {
        if !typed(names) {
            continue;
        }
        let id = format!("tablet:0:{}:{operation}", device.device);
        match action(&id, &fields)? {
            Action::Change { change, .. } => changes.push(change),
            _ => return Err("stale"),
        }
    }
    Ok(changes)
}

/// Turn the displayed binding and current field values into a typed intent.
/// Deliberately no localized parsing: number rows contain plain whole counts.
pub fn action(id: &str, fields: &BTreeMap<String, String>) -> Result<Action, &'static str> {
    if id == "tablet-refresh" {
        return Ok(Action::Refresh);
    }
    if let Some(id) = id.strip_prefix("tablet-select-") {
        return id.parse().map(Action::Select).map_err(|_| "stale");
    }
    let mut parts = id.strip_prefix("tablet:").ok_or("stale")?.splitn(3, ':');
    let serial = parts.next().ok_or("stale")?.parse().map_err(|_| "stale")?;
    let device = parts.next().ok_or("stale")?.parse().map_err(|_| "stale")?;
    let operation = parts.next().ok_or("stale")?;
    let percent = |name: &str, refusal: &'static str| -> Result<f64, &'static str> {
        fields
            .get(&number_id(device, name))
            .ok_or(refusal)?
            .trim()
            .parse::<i64>()
            .map(|value| value as f64 / 100.0)
            .map_err(|_| refusal)
    };
    let change = match operation {
        "output-auto" => Change::Output(Output::Automatic),
        "output-desktop" => Change::Output(Output::Desktop),
        "aspect-on" => Change::Aspect(true),
        "aspect-off" => Change::Aspect(false),
        "reset" => Change::Reset,
        "area" => {
            let area = Area {
                x: percent("area-x", "area_error")?,
                y: percent("area-y", "area_error")?,
                width: percent("area-width", "area_error")?,
                height: percent("area-height", "area_error")?,
            };
            if area.x < 0.0
                || area.y < 0.0
                || area.width <= 0.0
                || area.height <= 0.0
                || area.x + area.width > 1.0
                || area.y + area.height > 1.0
            {
                return Err("area_error");
            }
            Change::Area(area)
        }
        "pressure" => {
            let gamma = percent("pressure", "pressure_error")?;
            if !(0.1..=10.0).contains(&gamma) {
                return Err("pressure_error");
            }
            Change::Pressure(Pressure { gamma })
        }
        _ if operation.starts_with("output-display:") => Change::Output(Output::Display {
            name: operation[15..].to_owned(),
        }),
        _ if operation.starts_with("button:") => {
            let mut parts = operation[7..].split(':');
            let from = parts.next().ok_or("stale")?.parse().map_err(|_| "stale")?;
            let to = match parts.next().ok_or("stale")? {
                "off" => None,
                code => Some(code.parse().map_err(|_| "stale")?),
            };
            if parts.next().is_some() {
                return Err("stale");
            }
            Change::Button(Button { from, to })
        }
        _ => return Err("stale"),
    };
    Ok(Action::Change {
        target: Target { serial, device },
        change,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bindings_keep_target_and_utf8_and_fields_are_validated_before_dispatch() {
        let target = Target {
            serial: 4,
            device: 7,
        };
        let id = binding(target, "output-display:Bildschirm ü");
        assert_eq!(
            action(&id, &BTreeMap::new()).unwrap(),
            Action::Change {
                target,
                change: Change::Output(Output::Display {
                    name: "Bildschirm ü".into()
                })
            }
        );
        let fields = [
            ("area-x", "90"),
            ("area-y", "0"),
            ("area-width", "20"),
            ("area-height", "100"),
        ]
        .map(|(a, b)| (number_id(7, a), b.into()))
        .into_iter()
        .collect();
        assert_eq!(action(&binding(target, "area"), &fields), Err("area_error"));
    }

    fn tablet() -> Device {
        use crate::tablet::service::Settings;
        let current = Settings {
            output: Some(Output::Automatic),
            active_area: Some(Area {
                x: 0.0,
                y: 0.0,
                width: 1.0,
                height: 1.0,
            }),
            preserve_aspect: Some(false),
            pressure_curve: Some(Pressure { gamma: 1.0 }),
            buttons: Some(Vec::new()),
        };
        Device {
            device: 7,
            name: "Tablet".into(),
            size_mm: None,
            association: "serial".into(),
            defaults: current.clone(),
            current,
            configured: Settings::default(),
            problem: None,
            problem_code: None,
        }
    }
    fn model(device: Device) -> PageModel {
        let mut model = PageModel::default();
        model.selected = Some(device.device);
        model.read = true;
        model.inventory.serial = 4;
        model.inventory.devices = vec![device];
        model
    }
    fn shown(model: &PageModel) -> View {
        view(model, Language::English, &Drafts::new())
    }
    fn row<'a>(view: &'a View, id: &str) -> Option<&'a Row> {
        view.rows.iter().find(|row| row.id == id)
    }
    fn change(id: &str) -> Change {
        match action(id, &BTreeMap::new()).unwrap() {
            Action::Change { change, .. } => change,
            other => panic!("not a change: {other:?}"),
        }
    }

    #[test]
    fn typed_numbers_may_stand_between_spaces_and_a_bad_pressure_names_its_range() {
        let target = Target {
            serial: 4,
            device: 7,
        };
        let typed = |values: &[(&str, &str)]| -> BTreeMap<String, String> {
            values
                .iter()
                .map(|(name, value)| (number_id(7, name), (*value).to_owned()))
                .collect()
        };
        let area = typed(&[
            ("area-x", " 10"),
            ("area-y", "0 "),
            ("area-width", " 80 "),
            ("area-height", "\t100"),
        ]);
        assert_eq!(
            action(&binding(target, "area"), &area).unwrap(),
            Action::Change {
                target,
                change: Change::Area(Area {
                    x: 0.1,
                    y: 0.0,
                    width: 0.8,
                    height: 1.0
                })
            }
        );
        for refused in ["9", "1001", "", "much"] {
            assert_eq!(
                action(
                    &binding(target, "pressure"),
                    &typed(&[("pressure", refused)])
                ),
                Err("pressure_error"),
                "{refused:?}"
            );
        }
        assert!(action(
            &binding(target, "pressure"),
            &typed(&[("pressure", " 1000 ")])
        )
        .is_ok());
        let words = text(Language::English, "pressure_error");
        assert!(words.contains("10%") && words.contains("1000%"), "{words}");
    }

    #[test]
    fn only_failures_reach_the_notice_band() {
        let opening = shown(&PageModel::default());
        assert_eq!(opening.notice, None);
        assert_eq!(
            row(&opening, "tablet-status").unwrap().label,
            text(Language::English, "loading")
        );

        let mut none = PageModel::default();
        none.read = true;
        let none = shown(&none);
        assert!(row(&none, "tablet-status").is_none());
        assert!(
            row(&none, "tablet-empty").is_some(),
            "a desktop with no tablet answers serial zero"
        );

        let mut model = model(tablet());
        let idle = shown(&model);
        assert_eq!(idle.notice, None);
        assert!(row(&idle, "tablet-status").is_none());

        model.notice = Some(Notice::Saved);
        let saved = shown(&model);
        assert_eq!(saved.notice, None);
        assert_eq!(
            saved.rows[..idle.rows.len()],
            idle.rows[..],
            "nothing moved"
        );
        assert_eq!(
            saved.rows.last().unwrap().label,
            text(Language::English, "saved")
        );

        model.notice = Some(Notice::Failed);
        assert_eq!(
            shown(&model).notice.as_deref(),
            Some(text(Language::English, "failed"))
        );
    }

    #[test]
    fn aspect_is_one_check_box_that_asks_for_the_other_state() {
        let mut device = tablet();
        for on in [false, true] {
            device.current.preserve_aspect = Some(on);
            let view = shown(&model(device.clone()));
            let aspect = row(&view, "tablet-aspect").unwrap();
            assert_eq!(aspect.kind, seeddesk_control_ui::RowKind::Check(on));
            assert_eq!(
                change(aspect.action_id.as_deref().unwrap()),
                Change::Aspect(!on)
            );
        }
    }

    #[test]
    fn each_pen_button_is_one_list_naming_what_it_does() {
        let mut device = tablet();
        device.current.buttons = Some(vec![
            Button {
                from: 331,
                to: Some(273),
            },
            Button {
                from: 332,
                to: Some(999),
            },
        ]);
        let view = shown(&model(device));
        let list = |id: &str| match &row(&view, id).unwrap().kind {
            seeddesk_control_ui::RowKind::Dropdown(list) => list.clone(),
            other => panic!("not a list: {other:?}"),
        };
        let first = list("tablet-7-button-331");
        assert_eq!(first.shown(), (text(Language::English, "secondary"), true));
        let asked: Vec<_> = first
            .options
            .iter()
            .map(|option| change(&option.id))
            .collect();
        assert_eq!(
            asked,
            [Some(331), None, Some(272), Some(273), Some(274)]
                .map(|to| Change::Button(Button { from: 331, to }))
        );
        assert_eq!(
            list("tablet-7-button-332").shown(),
            (text(Language::English, "other_button"), false),
            "a button set to something this page does not offer says so"
        );
    }

    #[test]
    fn the_size_and_the_tools_heading_appear_only_with_something_to_say() {
        use crate::tablet::service::{Capabilities, Point, Tool};
        let mut model = model(tablet());
        let bare = shown(&model);
        assert!(row(&bare, "tablet-size").is_none());
        assert!(row(&bare, "tablet-tools").is_none());

        model.inventory.devices[0].size_mm = Some(Point { x: 224.0, y: 148.4 });
        model.inventory.tools = vec![Tool {
            device: 8,
            tool: 1,
            kind: "pen".into(),
            hardware_serial: 0,
            hardware_id: 0,
            unique: false,
            capabilities: Capabilities::default(),
        }];
        let sized = shown(&model);
        assert_eq!(
            row(&sized, "tablet-size").unwrap().label,
            "Drawing surface: 224 × 148 mm"
        );
        assert!(
            row(&sized, "tablet-tools").is_none(),
            "another tablet's pen is not this one's"
        );
        model.inventory.tools[0].device = 7;
        assert!(row(&shown(&model), "tablet-tools").is_some());
    }
}

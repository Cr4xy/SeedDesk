//! Prepared controls and action bindings. A painter needs no device policy.
use super::{
    locale::text,
    model::{Action, Change, Notice, PageModel, Target},
    service::{Area, Button, Device, Output, Pressure},
};
use seeddesk_control_ui::{Row, View};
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
/// The row id is stable for focus, while action_id captures the shown target.
pub fn view(model: &PageModel, language: Language, drafts: &Drafts) -> View {
    let tr = |key| text(language, key);
    let mut rows = vec![
        Row::text("tablet-scope", tr("scope")),
        Row::button("tablet-refresh", tr("refresh"), !model.busy()),
    ];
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
        rows.push(Row::heading("tablet-aspect", tr("aspect")));
        if let Some(aspect) = device.current.preserve_aspect {
            for (operation, key, on) in [("aspect-on", "on", true), ("aspect-off", "off", false)] {
                rows.push(bound(
                    Row::choice(
                        format!("tablet-{operation}"),
                        tr(key),
                        aspect == on,
                        available,
                    ),
                    target,
                    operation,
                ));
            }
        } else {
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
            for (from, label) in [(331, "first_button"), (332, "second_button")] {
                rows.push(Row::heading(&format!("tablet-button-{from}"), tr(label)));
                let current = buttons
                    .iter()
                    .find(|button| button.from == from)
                    .map_or(Some(from), |button| button.to);
                for (key, to) in [
                    ("identity", Some(from)),
                    ("disabled", None),
                    ("primary", Some(272)),
                    ("secondary", Some(273)),
                    ("middle", Some(274)),
                ] {
                    rows.push(bound(
                        Row::choice(
                            format!("tablet-button-{from}-{key}"),
                            tr(key),
                            current == to,
                            available,
                        ),
                        target,
                        &format!(
                            "button:{from}:{}",
                            to.map_or("off".into(), |code| code.to_string())
                        ),
                    ));
                }
            }
        } else {
            rows.push(Row::text("tablet-buttons-unsupported", tr("unsupported")));
        }
        rows.push(bound(
            Row::button("tablet-reset", tr("reset"), available),
            target,
            "reset",
        ));
        rows.push(Row::heading("tablet-tools", tr("tools")));
        for tool in model
            .inventory
            .tools
            .iter()
            .filter(|tool| tool.device == device.device)
        {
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
    } else if model.inventory.serial != 0 {
        rows.push(Row::text("tablet-empty", tr("empty")));
    }
    let notice = model.notice.as_ref().map(|notice| {
        tr(match notice {
            Notice::Loading => "loading",
            Notice::Changing => "changing",
            Notice::Unconfirmed => "unconfirmed",
            Notice::Unreachable => "unreachable",
            Notice::Incompatible => "incompatible",
            Notice::Refused => "refused",
            Notice::Removed => "removed",
            Notice::Stale => "stale",
            Notice::Failed => "failed",
            Notice::RollbackFailed => "rollback_failed",
            Notice::Saved => "saved",
            Notice::Unsaved => "unsaved",
            Notice::RestoreFailed => "restore_failed",
        })
        .to_owned()
    });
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
    let percent = |name: &str| -> Result<f64, &'static str> {
        fields
            .get(&number_id(device, name))
            .ok_or("area_error")?
            .parse::<i64>()
            .map(|value| value as f64 / 100.0)
            .map_err(|_| "area_error")
    };
    let change = match operation {
        "output-auto" => Change::Output(Output::Automatic),
        "output-desktop" => Change::Output(Output::Desktop),
        "aspect-on" => Change::Aspect(true),
        "aspect-off" => Change::Aspect(false),
        "reset" => Change::Reset,
        "area" => {
            let area = Area {
                x: percent("area-x")?,
                y: percent("area-y")?,
                width: percent("area-width")?,
                height: percent("area-height")?,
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
            let gamma = percent("pressure")?;
            if !(0.1..=10.0).contains(&gamma) {
                return Err("refused");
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
}

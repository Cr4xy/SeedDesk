//! Separates DRM connector state (status, modes, DPMS from sysfs) from attached display properties
//! (parsed solely from raw monitor Edid bytes).

use crate::machine::Machine;
use crate::probe::edid::Edid;
use crate::probe::util;
use crate::report::{Category, Group, Tone};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::regional;

pub const CONNECTOR: WidgetSource = widget_source!(Definition);

/// The most modes written on one line before the rest are counted.
const MOST_MODES: usize = 6;

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("displays", crate::locale::label("Displays"));
    let mut names = Vec::new();
    for card in super::graphics::cards(machine) {
        names.extend(connectors_of(machine, &card));
    }
    let total = names.len();
    // Sort connected ports first since most GPU ports are empty; sort_by_key's stability preserves
    // kernel ordering within each group.
    names.sort_by_key(|name| status(machine, name).as_deref() != Some("connected"));
    let connected = names
        .iter()
        .filter(|name| status(machine, name).as_deref() == Some("connected"))
        .count();
    for name in &names {
        category.add(connector(machine, name));
    }
    category.set_summary(match (connected, total) {
        (0, 0) => crate::locale::label("Displays"),
        (1, _) => crate::locale::label("1 display connected"),
        (connected, _) => crate::locale::label_message_raw(
            "{count} displays connected",
            &[("count", &regional::integer(connected))],
            format!(
                "{count} displays connected",
                count = regional::integer(connected)
            ),
        ),
    });
    category
}

/// Lists connectors for one card by matching /sys/class/drm's {card}-* naming (e.g. card0-DP-1),
/// disambiguating multi-GPU setups.
pub fn connectors_of(machine: &Machine, card: &str) -> Vec<String> {
    let prefix = format!("{card}-");
    machine.entries_starting("sys/class/drm", &prefix)
}

fn status(machine: &Machine, connector: &str) -> Option<String> {
    machine.line(&format!("sys/class/drm/{connector}/status"))
}

pub fn connector(machine: &Machine, connector: &str) -> Group {
    let directory = format!("sys/class/drm/{connector}");
    let status = status(machine, connector);
    let attached = status.as_deref() == Some("connected");
    let edid = machine
        .raw(&format!("{directory}/edid"))
        .as_deref()
        .and_then(Edid::parse);
    // Prefer the EDID monitor name over the port name as the group heading when available.
    let port = connector
        .split_once('-')
        .map_or(connector, |(_, port)| port)
        .to_owned();
    let title = match &edid {
        Some(edid) => edid.name(),
        None if attached => format!("Display on {port}"),
        None => format!("{port}, nothing connected"),
    };
    let mut group = Group::new(title, CONNECTOR).noted(connector.to_owned());
    group.row(crate::locale::label("Port"), port);
    group.toned(
        crate::locale::label("Status"),
        status.clone().unwrap_or_else(|| "unknown".to_owned()),
        if attached { Tone::Good } else { Tone::Normal },
    );
    group.optional(
        crate::locale::label("Enabled"),
        machine.line(&format!("{directory}/enabled")),
    );
    group.optional(
        crate::locale::label("Power"),
        machine.line(&format!("{directory}/dpms")),
    );
    group.optional(
        crate::locale::label("Connector ID"),
        machine.line(&format!("{directory}/connector_id")),
    );

    let modes: Vec<String> = machine
        .text(&format!("{directory}/modes"))
        .map(|text| {
            let mut seen: Vec<String> = Vec::new();
            for mode in text.lines().map(str::trim).filter(|mode| !mode.is_empty()) {
                // The kernel lists one line for every refresh rate a mode can
                // run at, so the same resolution appears many times over.
                if !seen.iter().any(|kept| kept == mode) {
                    seen.push(mode.to_owned());
                }
            }
            seen
        })
        .unwrap_or_default();
    if !modes.is_empty() {
        group.row(crate::locale::label("Best mode"), modes[0].clone());
        group.row(
            crate::locale::label("Modes offered"),
            regional::integer(modes.len()),
        );
        group.maybe(
            crate::locale::label("Modes"),
            util::list(&modes, MOST_MODES),
        );
    }

    if let Some(edid) = &edid {
        group.row(crate::locale::label("Made by"), edid.manufacturer.clone());
        group.optional(crate::locale::label("Model"), edid.model_name.clone());
        group.row(
            crate::locale::label("Product code"),
            format!("0x{:04X}", edid.product_code),
        );
        group.optional(crate::locale::label("Serial"), edid.serial_text.clone());
        group.optional(
            crate::locale::label("Serial number"),
            (edid.serial_number != 0).then(|| edid.serial_number.to_string()),
        );
        group.optional(crate::locale::label("Made"), manufactured(edid));
        group.row(
            crate::locale::label("EDID version"),
            format!("{}.{}", edid.version.0, edid.version.1),
        );
        group.row(
            crate::locale::label("Signal"),
            if edid.digital { "Digital" } else { "Analogue" },
        );
        group.optional(
            crate::locale::label("Preferred mode"),
            edid.preferred.map(|mode| mode.describe()),
        );
        group.optional(crate::locale::label("Panel size"), panel_size(edid));
        group.optional(crate::locale::label("Pixel density"), density(edid));
        group.optional(
            crate::locale::label("Extension blocks"),
            (edid.extensions > 0).then(|| edid.extensions.to_string()),
        );
    } else if attached {
        group.maybe(crate::locale::label("Display identity"), None::<String>);
    }
    group
}

fn manufactured(edid: &Edid) -> Option<String> {
    let year = edid.year?;
    Some(match edid.week {
        Some(week) => format!("Week {week} of {year}"),
        None => year.to_string(),
    })
}

fn panel_size(edid: &Edid) -> Option<String> {
    let width = edid.width_mm?;
    let height = edid.height_mm?;
    let text = format!(
        "{} \u{d7} {} mm",
        regional::integer(width),
        regional::integer(height)
    );
    Some(match edid.diagonal_inches() {
        Some(diagonal) => format!(
            "{text} ({diagonal} inch diagonal)",
            diagonal = regional::decimal(diagonal, 1)
        ),
        None => text,
    })
}

pub fn density(edid: &Edid) -> Option<String> {
    let mode = edid.preferred?;
    let width = edid.width_mm?;
    if width == 0 {
        return None;
    }
    let dots = f64::from(mode.width) * 25.4 / f64::from(width);
    Some(format!(
        "{dots} pixels per inch",
        dots = regional::decimal(dots, 0)
    ))
}

/// One connector's own line for the overview page.
pub fn one_line(machine: &Machine, connector: &str) -> String {
    let edid = machine
        .raw(&format!("sys/class/drm/{connector}/edid"))
        .as_deref()
        .and_then(Edid::parse);
    let port = connector
        .split_once('-')
        .map_or(connector, |(_, port)| port);
    let mode = machine
        .text(&format!("sys/class/drm/{connector}/modes"))
        .and_then(|text| text.lines().next().map(str::to_owned));
    match (edid, mode) {
        (Some(edid), Some(mode)) => format!("{port}: {}; offers {mode}", edid.name()),
        (Some(edid), None) => format!("{port}: {}", edid.name()),
        (None, Some(mode)) => format!("{port}: offers {mode}"),
        (None, None) => format!("{port}: connected"),
    }
}

/// Every connected connector, in the order the kernel numbered them.
pub fn connected(machine: &Machine) -> Vec<String> {
    let mut names = Vec::new();
    for card in super::graphics::cards(machine) {
        for connector in connectors_of(machine, &card) {
            if status(machine, &connector).as_deref() == Some("connected") {
                names.push(connector);
            }
        }
    }
    names
}

#[cfg(test)]
mod tests {
    use super::{category, connected, connectors_of, one_line};
    use crate::probe::edid::tests::block;
    use crate::report::Tone;
    use crate::scratch::{row, value, Scratch};

    fn desk(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("displays-{name}"));
        scratch.directory("sys/class/drm/card0");
        scratch.write_under(
            "sys/class/drm",
            &[
                ("card0-DP-1/status", "connected\n"),
                ("card0-DP-1/enabled", "enabled\n"),
                ("card0-DP-1/dpms", "On\n"),
                ("card0-DP-1/connector_id", "84\n"),
                (
                    "card0-DP-1/modes",
                    "3440x1440\n3440x1440\n3440x1440\n2560x1080\n1920x1080\n",
                ),
                ("card0-HDMI-A-1/status", "disconnected\n"),
                ("card0-HDMI-A-1/enabled", "disabled\n"),
            ],
        );
        scratch.write_bytes("sys/class/drm/card0-DP-1/edid", &block());
        scratch
    }

    #[test]
    fn a_connector_belongs_to_the_card_it_is_named_for() {
        let scratch = desk("belongs");
        let machine = scratch.machine();
        assert_eq!(
            connectors_of(&machine, "card0"),
            vec!["card0-DP-1", "card0-HDMI-A-1"]
        );
        assert_eq!(connectors_of(&machine, "card1"), Vec::<String>::new());
        assert_eq!(connected(&machine), vec!["card0-DP-1"]);
    }

    #[test]
    fn a_connected_monitor_is_named_by_what_it_said_about_itself() {
        let scratch = desk("named");
        let category = category(&scratch.machine());
        assert_eq!(category.summary, "1 display connected");
        let display = &category.groups[0];
        assert_eq!(display.title, "DEL AW3423DW");
        assert_eq!(display.note.as_deref(), Some("card0-DP-1"));
        assert_eq!(value(display, "Port"), "DP-1");
        assert_eq!(value(display, "Status"), "connected");
        assert_eq!(display.rows[1].tone, Tone::Good);
        assert_eq!(value(display, "Best mode"), "3440x1440");
        assert_eq!(
            value(display, "Modes offered"),
            "3",
            "one resolution offered at three refresh rates is one mode"
        );
        assert_eq!(value(display, "Made by"), "DEL");
        assert_eq!(value(display, "Made"), "Week 24 of 2024");
        assert_eq!(value(display, "Signal"), "Digital");
        assert_eq!(
            value(display, "Preferred mode"),
            "3440\u{d7}1440 at 60.0 Hz"
        );
        assert!(value(display, "Panel size").starts_with("797 \u{d7} 334 mm"));
    }

    #[test]
    fn a_port_with_a_monitor_on_it_is_listed_before_an_empty_one() {
        let scratch = Scratch::new("displays-order");
        scratch.directory("sys/class/drm/card0");
        scratch.write_under(
            "sys/class/drm",
            &[
                ("card0-DP-1/status", "disconnected\n"),
                ("card0-DP-2/status", "connected\n"),
                ("card0-DP-3/status", "disconnected\n"),
            ],
        );
        let category = category(&scratch.machine());
        assert_eq!(category.groups[0].note.as_deref(), Some("card0-DP-2"));
        assert_eq!(category.groups[1].note.as_deref(), Some("card0-DP-1"));
        assert_eq!(category.groups[2].note.as_deref(), Some("card0-DP-3"));
    }

    #[test]
    fn an_empty_connector_is_described_as_the_port_it_is() {
        let scratch = desk("empty");
        let category = category(&scratch.machine());
        let port = &category.groups[1];
        assert_eq!(port.title, "HDMI-A-1, nothing connected");
        assert_eq!(value(port, "Status"), "disconnected");
        assert_eq!(port.rows[1].tone, Tone::Normal);
    }

    #[test]
    fn a_connected_display_that_said_nothing_about_itself_says_so() {
        let scratch = Scratch::new("displays-anonymous");
        scratch.directory("sys/class/drm/card0");
        scratch.write_under(
            "sys/class/drm/card0-Virtual-1",
            &[("status", "connected\n"), ("modes", "1920x1080\n")],
        );
        let category = category(&scratch.machine());
        let display = &category.groups[0];
        assert_eq!(display.title, "Display on Virtual-1");
        assert_eq!(row(display, "Display identity").tone, Tone::Absent);
    }

    #[test]
    fn one_connector_reads_as_one_line_for_the_overview() {
        let scratch = desk("overview");
        let machine = scratch.machine();
        assert_eq!(
            one_line(&machine, "card0-DP-1"),
            "DP-1: DEL AW3423DW; offers 3440x1440"
        );
        scratch.write("sys/class/drm/card0-Virtual-1/modes", "1920x1080\n");
        assert_eq!(
            one_line(&machine, "card0-Virtual-1"),
            "Virtual-1: offers 1920x1080"
        );
    }

    #[test]
    fn a_machine_with_no_connectors_has_no_display_page() {
        let scratch = Scratch::new("displays-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}

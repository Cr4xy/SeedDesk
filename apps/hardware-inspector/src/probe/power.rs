//! Batteries, mains adapters, backlights, and what the machine is allowed to
//! draw and how it is allowed to sleep.

use crate::format;
use crate::machine::Machine;
use crate::probe::util;
use crate::report::{BarScale, Category, Group, Tone};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::regional;

pub const SUPPLY: WidgetSource = widget_source!(Definition);
pub const BACKLIGHT: WidgetSource = widget_source!(Definition);
pub const POLICY: WidgetSource = widget_source!(Definition);

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("power", crate::locale::label("Power"));
    let supplies = supplies(machine);
    for name in &supplies {
        category.add(supply(machine, name));
    }
    for name in machine.entries("sys/class/backlight") {
        category.add(backlight(machine, &name));
    }
    category.add(policy(machine));
    category.set_summary(summary(machine, &supplies));
    category
}

fn summary(machine: &Machine, supplies: &[String]) -> crate::locale::Label {
    for name in supplies {
        let directory = format!("sys/class/power_supply/{name}");
        if machine.line(&format!("{directory}/type")).as_deref() != Some("Battery") {
            continue;
        }
        let Some(capacity) = machine.number(&format!("{directory}/capacity")) else {
            continue;
        };
        return match machine.line(&format!("{directory}/status")) {
            Some(status) => crate::locale::label_with_detail(
                "Battery {name} is at {capacity}%.",
                &[("name", name), ("capacity", &capacity.to_string())],
                format!("{name} at {capacity}%, {}", status.to_lowercase()),
                status,
            ),
            None => crate::locale::label_message_raw(
                "{name} at {capacity}%",
                &[
                    ("name", &(name).to_string()),
                    ("capacity", &(capacity).to_string()),
                ],
                format!("{name} at {capacity}%"),
            ),
        };
    }
    if supplies.is_empty() {
        crate::locale::label("Power")
    } else {
        crate::locale::label_plural("summary.power", supplies.len() as u64, &[])
    }
}

/// Every power supply the kernel knows about: the machine's own batteries and
/// adapters, and the cells inside wireless peripherals.
pub fn supplies(machine: &Machine) -> Vec<String> {
    machine.entries("sys/class/power_supply")
}

pub fn supply(machine: &Machine, name: &str) -> Group {
    let directory = format!("sys/class/power_supply/{name}");
    let kind = machine.line(&format!("{directory}/type"));
    let model = machine
        .line(&format!("{directory}/model_name"))
        .and_then(|model| format::tidy(&model));
    let title = match (&kind, &model) {
        (Some(kind), Some(model)) => format!("{kind} {model}"),
        (Some(kind), None) => format!("{kind} {name}"),
        (None, _) => format!("Power supply {name}"),
    };
    let mut group = Group::new(title, SUPPLY).noted(name.to_owned());
    group.row(crate::locale::label("Name"), name);
    group.maybe(crate::locale::label("Kind"), kind.clone());
    group.optional(crate::locale::label("Model"), model);
    group.optional(
        crate::locale::label("Manufacturer"),
        machine
            .line(&format!("{directory}/manufacturer"))
            .and_then(|maker| format::tidy(&maker)),
    );
    group.optional(
        crate::locale::label("Serial"),
        machine
            .line(&format!("{directory}/serial_number"))
            .and_then(|serial| format::tidy(&serial)),
    );
    group.optional(
        crate::locale::label("Technology"),
        machine.line(&format!("{directory}/technology")),
    );
    group.optional(
        crate::locale::label("Scope"),
        machine.line(&format!("{directory}/scope")),
    );
    if let Some(status) = machine.line(&format!("{directory}/status")) {
        let tone = match status.as_str() {
            "Charging" | "Full" => Tone::Good,
            _ => Tone::Normal,
        };
        group.toned(crate::locale::label("Status"), status, tone);
    }
    group.optional(
        crate::locale::label("Connected"),
        machine.flag(&format!("{directory}/online")).map(|online| {
            if online {
                crate::locale::label("Yes")
            } else {
                crate::locale::label("No")
            }
        }),
    );
    group.optional(
        crate::locale::label("Present"),
        machine
            .flag(&format!("{directory}/present"))
            .map(|present| {
                if present {
                    crate::locale::label("Yes")
                } else {
                    crate::locale::label("No")
                }
            }),
    );
    if let Some(capacity) = machine.number(&format!("{directory}/capacity")) {
        let fraction = capacity as f64 / 100.0;
        group.bar_scaled(
            crate::locale::label("Charge"),
            format::percent(fraction),
            fraction,
            BarScale::Charge,
        );
    }
    group.optional(
        crate::locale::label("Charge level"),
        machine.line(&format!("{directory}/capacity_level")),
    );

    // A battery states its charge in energy or in charge, never both, and which
    // one depends on the driver rather than on the battery.
    energy_rows(&mut group, machine, &directory);

    group.optional(
        crate::locale::label("Voltage"),
        machine
            .signed(&format!("{directory}/voltage_now"))
            .map(|microvolts| format::millivolts(microvolts / 1000)),
    );
    group.optional(
        crate::locale::label("Design voltage"),
        machine
            .signed(&format!("{directory}/voltage_min_design"))
            .map(|microvolts| format::millivolts(microvolts / 1000)),
    );
    group.optional(
        crate::locale::label("Current"),
        machine
            .signed(&format!("{directory}/current_now"))
            .map(format::microamperes),
    );
    group.optional(
        crate::locale::label("Power draw"),
        machine
            .signed(&format!("{directory}/power_now"))
            .map(format::microwatts),
    );
    group.optional(
        crate::locale::label("Charge cycles"),
        machine
            .number(&format!("{directory}/cycle_count"))
            .filter(|count| *count > 0)
            .map(format::thousands),
    );
    group.optional(
        crate::locale::label("Temperature"),
        machine
            .signed(&format!("{directory}/temp"))
            .map(|tenths| format::millidegrees(tenths * 100)),
    );
    group.optional(
        crate::locale::label("Time to empty"),
        machine
            .number(&format!("{directory}/time_to_empty_now"))
            .map(format::duration),
    );
    group.optional(
        crate::locale::label("Time to full"),
        machine
            .number(&format!("{directory}/time_to_full_now"))
            .map(format::duration),
    );
    group
}

fn energy_rows(group: &mut Group, machine: &Machine, directory: &str) {
    for (kind, unit) in [("energy", "Wh"), ("charge", "Ah")] {
        let now = machine.signed(&format!("{directory}/{kind}_now"));
        let full = machine.signed(&format!("{directory}/{kind}_full"));
        let design = machine.signed(&format!("{directory}/{kind}_full_design"));
        let write = |value: i64| match unit {
            "Wh" => format::microwatt_hours(value),
            _ => format!("{} Ah", regional::decimal(value as f64 / 1_000_000.0, 2)),
        };
        if let (Some(now), Some(full)) = (now, full) {
            group.row(
                crate::locale::label("Stored"),
                crate::locale::label_message_raw(
                    "{stored} of {full}",
                    &[
                        ("stored", &(write(now)).to_string()),
                        ("full", &(write(full)).to_string()),
                    ],
                    format!(
                        "{stored} of {full}",
                        stored = write(now),
                        full = write(full)
                    ),
                ),
            );
        } else if let Some(now) = now {
            group.row(crate::locale::label("Stored"), write(now));
        }
        if let (Some(full), Some(design)) = (full, design) {
            if design > 0 {
                let health = full as f64 / design as f64;
                let full_text = write(full);
                let design_text = write(design);
                let percent = format::percent(health);
                group.bar_scaled(
                    crate::locale::label("Health"),
                    crate::locale::label_message_raw(
                        "{percent} ({full} of an original {design})",
                        &[
                            ("percent", &percent),
                            ("full", &full_text),
                            ("design", &design_text),
                        ],
                        format!("{percent} ({full_text} of an original {design_text})"),
                    ),
                    health,
                    BarScale::Health,
                );
            }
        }
    }
}

pub fn backlight(machine: &Machine, name: &str) -> Group {
    let directory = format!("sys/class/backlight/{name}");
    let mut group = Group::new(
        crate::locale::label_message_raw(
            "Backlight {name}",
            &[("name", name)],
            format!("Backlight {name}"),
        ),
        BACKLIGHT,
    )
    .noted(name.to_owned());
    group.optional(
        crate::locale::label("Kind"),
        machine.line(&format!("{directory}/type")),
    );
    let maximum = machine.number(&format!("{directory}/max_brightness"));
    let current = machine
        .number(&format!("{directory}/actual_brightness"))
        .or_else(|| machine.number(&format!("{directory}/brightness")));
    match (current, maximum) {
        (Some(current), Some(maximum)) if maximum > 0 => {
            let fraction = current as f64 / maximum as f64;
            let percent = format::percent(fraction);
            let current_text = regional::integer(current);
            let maximum_text = regional::integer(maximum);
            group.bar_scaled(
                crate::locale::label("Brightness"),
                crate::locale::label_message_raw(
                    "{percent} ({current} of {maximum})",
                    &[
                        ("percent", &percent),
                        ("current", &current_text),
                        ("maximum", &maximum_text),
                    ],
                    format!("{percent} ({current_text} of {maximum_text})"),
                ),
                fraction,
                BarScale::Neutral,
            );
        }
        (Some(current), _) => group.row(crate::locale::label("Brightness"), current.to_string()),
        _ => {}
    }
    group.optional(
        crate::locale::label("Power"),
        machine.line(&format!("{directory}/bl_power")),
    );
    group
}

pub fn policy(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Power policy"), POLICY);
    group.optional(
        crate::locale::label("Sleep states"),
        machine.line("sys/power/state"),
    );
    group.optional(
        crate::locale::label("Suspend to memory"),
        machine
            .line("sys/power/mem_sleep")
            .and_then(|line| chosen(&line)),
    );
    group.optional(
        crate::locale::label("Hibernation target"),
        machine
            .line("sys/power/disk")
            .and_then(|line| chosen(&line)),
    );
    group.optional(
        crate::locale::label("Wake-up sources"),
        machine
            .entries("sys/class/wakeup")
            .len()
            .checked_sub(0)
            .filter(|count| *count > 0)
            .map(|count| count.to_string()),
    );

    // The running average power limit interface is where a modern machine
    // states what its package is allowed to draw.
    let zones = machine.entries_starting("sys/class/powercap", "intel-rapl");
    let mut caps = Vec::new();
    for zone in zones.iter().filter(|zone| zone.contains(':')) {
        let directory = format!("sys/class/powercap/{zone}");
        let Some(name) = machine.line(&format!("{directory}/name")) else {
            continue;
        };
        if let Some(limit) = machine.signed(&format!("{directory}/constraint_0_power_limit_uw")) {
            caps.push(format!("{name} {}", format::microwatts(limit)));
        }
    }
    group.maybe(crate::locale::label("Power limits"), util::list(&caps, 4));
    group
}

/// The chosen option out of a `sysfs` line that lists them all with the current
/// one in square brackets.
fn chosen(line: &str) -> Option<String> {
    line.split_whitespace()
        .find_map(|word| word.strip_prefix('[')?.strip_suffix(']'))
        .map(str::to_owned)
        .or_else(|| Some(line.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::{category, chosen, supplies};
    use crate::scratch::{row, value, Scratch};

    fn laptop(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("power-{name}"));
        scratch.write_under(
            "sys/class/power_supply/BAT0",
            &[
                ("type", "Battery\n"),
                ("status", "Discharging\n"),
                ("present", "1\n"),
                ("capacity", "68\n"),
                ("capacity_level", "Normal\n"),
                ("energy_now", "35360000\n"),
                ("energy_full", "52000000\n"),
                ("energy_full_design", "60000000\n"),
                ("voltage_now", "11400000\n"),
                ("power_now", "8250000\n"),
                ("cycle_count", "214\n"),
                ("model_name", "DELL 5XJ2N12\n"),
                ("manufacturer", "SMP\n"),
                ("technology", "Li-ion\n"),
            ],
        );
        scratch.write_all(&[
            ("sys/class/power_supply/AC/type", "Mains\n"),
            ("sys/class/power_supply/AC/online", "0\n"),
            ("sys/class/backlight/intel_backlight/type", "raw\n"),
            (
                "sys/class/backlight/intel_backlight/max_brightness",
                "96000\n",
            ),
            (
                "sys/class/backlight/intel_backlight/actual_brightness",
                "48000\n",
            ),
            ("sys/power/state", "freeze mem disk\n"),
            ("sys/power/mem_sleep", "s2idle [deep]\n"),
            ("sys/class/powercap/intel-rapl:0/name", "package-0\n"),
            (
                "sys/class/powercap/intel-rapl:0/constraint_0_power_limit_uw",
                "45000000\n",
            ),
        ]);
        scratch
    }

    #[test]
    fn a_battery_says_its_charge_and_how_much_of_it_the_years_have_taken() {
        let scratch = laptop("battery");
        let machine = scratch.machine();
        assert_eq!(supplies(&machine), vec!["AC", "BAT0"]);
        let category = category(&machine);
        assert_eq!(category.id, "power");
        assert_eq!(category.summary, "BAT0 at 68%, discharging");
        let battery = category
            .groups
            .iter()
            .find(|group| group.note.as_deref() == Some("BAT0"))
            .expect("a battery group");
        assert_eq!(battery.title, "Battery DELL 5XJ2N12");
        assert_eq!(value(battery, "Charge"), "68%");
        assert_eq!(
            row(battery, "Charge").bar,
            Some(crate::report::Bar {
                fraction: 0.68,
                scale: crate::report::BarScale::Charge,
            })
        );
        assert_eq!(value(battery, "Stored"), "35.36 Wh of 52.00 Wh");
        assert_eq!(
            value(battery, "Health"),
            "87% (52.00 Wh of an original 60.00 Wh)"
        );
        assert_eq!(
            row(battery, "Health").bar.map(|bar| bar.scale),
            Some(crate::report::BarScale::Health)
        );
        assert_eq!(value(battery, "Voltage"), "11.400 V");
        assert_eq!(value(battery, "Power draw"), "8.25 W");
        assert_eq!(value(battery, "Charge cycles"), "214");
    }

    #[test]
    fn a_mains_adapter_says_only_whether_it_is_plugged_in() {
        let scratch = laptop("mains");
        let category = category(&scratch.machine());
        let mains = category
            .groups
            .iter()
            .find(|group| group.note.as_deref() == Some("AC"))
            .expect("a mains group");
        assert_eq!(mains.title, "Mains AC");
        assert_eq!(value(mains, "Connected"), "No");
    }

    #[test]
    fn a_backlight_and_the_sleep_states_are_read_too() {
        let scratch = laptop("policy");
        let category = category(&scratch.machine());
        let backlight = category
            .groups
            .iter()
            .find(|group| group.title.starts_with("Backlight"))
            .expect("a backlight group");
        assert_eq!(value(backlight, "Brightness"), "50% (48000 of 96000)");
        assert_eq!(
            row(backlight, "Brightness").bar,
            Some(crate::report::Bar {
                fraction: 0.5,
                scale: crate::report::BarScale::Neutral,
            }),
            "half of the maximum reads as half a neutral bar"
        );
        let policy = category.groups.last().expect("a policy group");
        assert_eq!(value(policy, "Sleep states"), "freeze mem disk");
        assert_eq!(value(policy, "Suspend to memory"), "deep");
        assert_eq!(value(policy, "Power limits"), "package-0 45.00 W");
    }

    #[test]
    fn the_chosen_state_is_read_out_of_the_list_of_them() {
        assert_eq!(chosen("s2idle [deep]").as_deref(), Some("deep"));
        assert_eq!(chosen("s2idle").as_deref(), Some("s2idle"));
    }

    #[test]
    fn a_machine_with_no_batteries_and_no_policy_has_no_power_page() {
        let scratch = Scratch::new("power-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}

//! Reads Linux hwmon monitoring chips (numbered channels like temp1_input with optional _label
//! files) and thermal zones.

use crate::format;
use crate::machine::Machine;
use crate::report::{Category, Group, Tone};
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::regional;

pub const CHIP: WidgetSource = widget_source!(Definition);
pub const THERMAL: WidgetSource = widget_source!(Definition);

/// The most channels of one kind described on one chip. Far above any real
/// chip, and a stop for a driver that numbers them without limit.
const MOST_CHANNELS: usize = 64;

/// Millidegree C cap to ignore unset driver thresholds (e.g. NVMe 0xFFFF K -> ~65,000 C).
const HIGHEST_TEMPERATURE_LIMIT: i64 = 250_000;

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("sensors", crate::locale::label("Sensors"));
    let chips = machine.entries_starting("sys/class/hwmon", "hwmon");
    let mut hottest: Option<(String, i64)> = None;
    for chip in &chips {
        let published = machine.entries(&format!("sys/class/hwmon/{chip}"));
        let group = chip_group(machine, chip, &published);
        if let Some(reading) = warmest(machine, chip, &published) {
            if hottest.as_ref().is_none_or(|(_, hot)| reading.1 > *hot) {
                hottest = Some(reading);
            }
        }
        category.add(group);
    }
    category.add(thermal_zones(machine));
    category.set_summary(match hottest {
        Some((name, millidegrees)) => crate::locale::label_with_detail(
            "Highest reported temperature: {temperature}.",
            &[("temperature", &format::millidegrees(millidegrees))],
            format!("{name} at {}", format::millidegrees(millidegrees)),
            name,
        ),
        None if chips.is_empty() => crate::locale::label("Sensors"),
        None => crate::locale::label_plural(
            "{count} monitoring chips",
            chips.len() as u64,
            &[("count", &(chips.len()).to_string())],
        ),
    });
    category
}

fn warmest(machine: &Machine, chip: &str, published: &[String]) -> Option<(String, i64)> {
    let directory = format!("sys/class/hwmon/{chip}");
    let chip_name = machine
        .line(&format!("{directory}/name"))
        .unwrap_or_else(|| chip.to_owned());
    let mut hottest: Option<(String, i64)> = None;
    for index in channel_numbers(published, "temp") {
        let Some(reading) = machine.signed(&format!("{directory}/temp{index}_input")) else {
            continue;
        };
        let label = machine
            .line(&format!("{directory}/temp{index}_label"))
            .map_or_else(|| chip_name.clone(), |label| format!("{chip_name} {label}"));
        if hottest.as_ref().is_none_or(|(_, hot)| reading > *hot) {
            hottest = Some((label, reading));
        }
    }
    hottest
}

pub fn chip_group(machine: &Machine, chip: &str, published: &[String]) -> Group {
    let directory = format!("sys/class/hwmon/{chip}");
    let name = machine.line(&format!("{directory}/name"));
    let title = name
        .clone()
        .unwrap_or_else(|| format!("Monitoring chip {chip}"));
    let mut group = Group::new(title, CHIP).noted(chip.to_owned());
    group.row(crate::locale::label("Chip"), chip);
    group.maybe(crate::locale::label("Name"), name);
    group.optional(
        crate::locale::label("Driver"),
        machine.link_name(&format!("{directory}/device/driver")),
    );

    for (kind, write) in [
        (
            "temp",
            &(|value| format::millidegrees(value)) as &dyn Fn(i64) -> String,
        ),
        ("fan", &|value| format!("{} rpm", regional::integer(value))),
        ("in", &|value| format::millivolts(value)),
        ("curr", &|milliamps| {
            format!("{} A", regional::decimal(milliamps as f64 / 1000.0, 3))
        }),
        ("power", &format::microwatts),
        ("freq", &|value: i64| {
            format::kilohertz(value.unsigned_abs() / 1000)
        }),
    ] {
        channels(&mut group, machine, &directory, published, kind, write);
    }
    group
}

fn channels(
    group: &mut Group,
    machine: &Machine,
    directory: &str,
    published: &[String],
    kind: &str,
    write: &dyn Fn(i64) -> String,
) {
    for index in channel_numbers(published, kind) {
        let reading = machine
            .signed(&format!("{directory}/{kind}{index}_input"))
            .or_else(|| {
                (kind == "power")
                    .then(|| machine.signed(&format!("{directory}/{kind}{index}_average")))
                    .flatten()
            });
        let Some(value) = reading else {
            continue;
        };
        let label = machine
            .line(&format!("{directory}/{kind}{index}_label"))
            .unwrap_or_else(|| format!("{kind}{index}"));
        let mut text = write(value);
        let plausible = |limit: Option<i64>| {
            limit.filter(|limit| kind != "temp" || *limit <= HIGHEST_TEMPERATURE_LIMIT)
        };
        let critical = plausible(machine.signed(&format!("{directory}/{kind}{index}_crit")));
        let maximum = plausible(machine.signed(&format!("{directory}/{kind}{index}_max")));
        if let Some(limit) = critical.or(maximum) {
            text.push_str(&format!(" (limit {})", write(limit)));
        }
        let tone = match critical.or(maximum) {
            Some(limit) if limit > 0 && value >= limit => Tone::Bad,
            _ => Tone::Normal,
        };
        group.explained(label, text, tone, crate::help::sensor(kind));
    }
}

/// Extracts published channel indices from the directory listing instead of probing 0..64, avoiding
/// wasted sysfs reads and finding high-numbered channels. Power sensors also accept `_average`
/// because many drivers (e.g. amdgpu, acpi_power_meter) expose only averaged power.
fn channel_numbers(published: &[String], kind: &str) -> Vec<u32> {
    let mut numbers: Vec<u32> = published
        .iter()
        .filter_map(|name| {
            let rest = name.strip_prefix(kind)?;
            let digits = rest.strip_suffix("_input").or_else(|| {
                (kind == "power")
                    .then(|| rest.strip_suffix("_average"))
                    .flatten()
            })?;
            digits.parse::<u32>().ok()
        })
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    numbers.truncate(MOST_CHANNELS);
    numbers
}

pub fn thermal_zones(machine: &Machine) -> Group {
    let mut group = Group::new(crate::locale::label("Thermal zones"), THERMAL);
    for zone in machine.entries_starting("sys/class/thermal", "thermal_zone") {
        let directory = format!("sys/class/thermal/{zone}");
        let kind = machine
            .line(&format!("{directory}/type"))
            .unwrap_or_else(|| zone.clone());
        let Some(temperature) = machine.signed(&format!("{directory}/temp")) else {
            continue;
        };
        let policy = machine
            .line(&format!("{directory}/policy"))
            .map_or_else(String::new, |policy| format!(", governed by {policy}"));
        group.row(
            kind,
            format!("{}{policy}", format::millidegrees(temperature)),
        );
    }
    let coolers = machine.entries_starting("sys/class/thermal", "cooling_device");
    if !coolers.is_empty() {
        group.row(
            crate::locale::label("Cooling devices"),
            coolers.len().to_string(),
        );
        // A cooling device that is not at rest is the machine actively holding
        // itself back, which is worth naming rather than counting.
        let working: Vec<String> = coolers
            .iter()
            .filter_map(|cooler| {
                let directory = format!("sys/class/thermal/{cooler}");
                let state = machine.number(&format!("{directory}/cur_state"))?;
                let maximum = machine.number(&format!("{directory}/max_state"))?;
                let kind = machine.line(&format!("{directory}/type"))?;
                (state > 0).then(|| format!("{kind} at {state} of {maximum}"))
            })
            .collect();
        group.maybe(
            crate::locale::label("Cooling in action"),
            if working.is_empty() {
                Some(crate::locale::label("Nothing is being held back"))
            } else {
                crate::probe::util::list(&working, 4).map(crate::locale::Label::from)
            },
        );
    }
    group
}

#[cfg(test)]
mod tests {
    use super::category;
    use crate::report::Tone;
    use crate::scratch::{group, row, value, Scratch};

    fn board(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("sensors-{name}"));
        scratch.write_under(
            "sys/class/hwmon/hwmon3",
            &[
                ("name", "k10temp\n"),
                ("temp1_input", "62375\n"),
                ("temp1_label", "Tctl\n"),
                ("temp2_input", "95000\n"),
                ("temp2_label", "Tccd1\n"),
                ("temp2_crit", "95000\n"),
                ("fan1_input", "1180\n"),
                ("in0_input", "1337\n"),
                ("power1_input", "65500000\n"),
            ],
        );
        // temp2_max is what NVMe writes when no threshold is set at all.
        scratch.write_under(
            "sys/class/hwmon/hwmon0",
            &[
                ("name", "nvme\n"),
                ("temp1_input", "41850\n"),
                ("temp1_label", "Composite\n"),
                ("temp1_crit", "84850\n"),
                ("temp2_input", "43850\n"),
                ("temp2_label", "Sensor 1\n"),
                ("temp2_max", "65261850\n"),
            ],
        );
        scratch.write_under(
            "sys/class/thermal",
            &[
                ("thermal_zone0/type", "acpitz\n"),
                ("thermal_zone0/temp", "27800\n"),
                ("thermal_zone0/policy", "step_wise\n"),
                ("cooling_device0/type", "Processor\n"),
                ("cooling_device0/cur_state", "0\n"),
                ("cooling_device0/max_state", "3\n"),
                ("cooling_device1/type", "intel_powerclamp\n"),
                ("cooling_device1/cur_state", "2\n"),
                ("cooling_device1/max_state", "50\n"),
            ],
        );
        scratch
    }

    #[test]
    fn each_chip_reports_every_channel_it_publishes_under_its_own_label() {
        let scratch = board("channels");
        let category = category(&scratch.machine());
        assert_eq!(category.id, "sensors");
        assert_eq!(category.summary, "k10temp Tccd1 at 95.0 \u{b0}C");
        let chip = group(&category, "k10temp");
        assert_eq!(value(chip, "Tctl"), "62.4 \u{b0}C");
        assert_eq!(value(chip, "fan1"), "1180 rpm");
        assert_eq!(value(chip, "in0"), "1.337 V");
        assert_eq!(value(chip, "power1"), "65.50 W");
    }

    #[test]
    fn a_reading_that_has_reached_its_own_critical_point_is_coloured_as_one() {
        let scratch = board("critical");
        let category = category(&scratch.machine());
        let chip = group(&category, "k10temp");
        let hot = row(chip, "Tccd1");
        assert_eq!(hot.value, "95.0 \u{b0}C (limit 95.0 \u{b0}C)");
        assert_eq!(hot.tone, Tone::Bad);
        assert_eq!(row(chip, "Tctl").tone, Tone::Normal);
    }

    #[test]
    fn a_threshold_a_driver_never_set_is_not_repeated_as_one() {
        let scratch = board("unset");
        let category = category(&scratch.machine());
        let disk = group(&category, "nvme");
        assert_eq!(
            value(disk, "Composite"),
            "41.9 \u{b0}C (limit 84.8 \u{b0}C)"
        );
        assert_eq!(
            value(disk, "Sensor 1"),
            "43.9 \u{b0}C",
            "sixty-five thousand degrees is the driver saying there is no limit"
        );
    }

    #[test]
    fn a_cooling_device_that_is_holding_the_machine_back_is_named() {
        let scratch = board("cooling");
        let category = category(&scratch.machine());
        let thermal = group(&category, "Thermal zones");
        assert_eq!(
            value(thermal, "acpitz"),
            "27.8 \u{b0}C, governed by step_wise"
        );
        assert_eq!(value(thermal, "Cooling devices"), "2");
        assert_eq!(
            value(thermal, "Cooling in action"),
            "intel_powerclamp at 2 of 50"
        );
    }

    #[test]
    fn power_average_channels_are_reported_without_duplicating_power_input() {
        let scratch = Scratch::new("sensors-power-average");
        scratch.write_under(
            "sys/class/hwmon/hwmon1",
            &[
                ("name", "amdgpu\n"),
                ("power1_average", "38750000\n"),
                ("power1_label", "PPT\n"),
                ("power2_input", "12000000\n"),
                ("power2_average", "15000000\n"),
                ("power2_label", "SoC\n"),
            ],
        );
        let category = category(&scratch.machine());
        let chip = group(&category, "amdgpu");
        assert_eq!(value(chip, "PPT"), "38.75 W");
        assert_eq!(value(chip, "SoC"), "12.00 W");
        assert_eq!(chip.rows.iter().filter(|row| row.label == "SoC").count(), 1);
    }

    #[test]
    fn a_machine_with_no_sensors_has_no_sensor_page() {
        let scratch = Scratch::new("sensors-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }

    #[test]
    fn sensor_units_and_help_follow_the_channel_kind_not_the_driver_label() {
        let scratch = board("typed-help");
        let chip = "sys/class/hwmon/hwmon3";
        for (kind, raw, expected, term) in [
            ("temp", "42000", "42.0 °C", "temperature"),
            ("fan", "1200", "1200 rpm", "fan speed"),
            ("in", "1200", "1.200 V", "voltage"),
            ("curr", "1500", "1.500 A", "current"),
            ("power", "2500000", "2.50 W", "power"),
            ("freq", "100000000", "100 MHz", "frequency"),
        ] {
            scratch.write(&format!("{chip}/{kind}7_input"), raw);
            // An arbitrary driver label can even collide with a fixed row name.
            scratch.write(&format!("{chip}/{kind}7_label"), "Name");
            if kind == "curr" {
                scratch.write(&format!("{chip}/{kind}7_max"), "2000");
            }
            let machine = scratch.machine();
            let group = super::chip_group(&machine, "hwmon3", &machine.entries(chip));
            let row = group
                .rows
                .iter()
                .find(|row| row.help == Some(crate::help::sensor(kind)) && row.label == "Name")
                .unwrap();
            if kind == "curr" {
                assert_eq!(row.value, "1.500 A (limit 2.000 A)");
            } else {
                assert_eq!(row.value, expected);
            }
            assert!(crate::help::reading(&group, row).contains(term));
        }
    }
}

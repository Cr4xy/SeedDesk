//! The network interfaces: what they are, what they are attached to, whether
//! they have a link, and what has crossed them since the machine started.

use seeddesk_app_drawing::widget_source;
use std::collections::BTreeMap;

use crate::format;
use crate::ids;
use crate::machine::Machine;
use crate::probe::util::{self, PciIdentity};
use crate::report::{Category, Group, Tone};
use seeddesk_app_drawing::widget::WidgetSource;

pub const INTERFACE: WidgetSource = widget_source!(Definition);

pub fn category(machine: &Machine) -> Category {
    let mut category = Category::new("network", crate::locale::label("Network"));
    let names = interfaces(machine);
    let addresses = ipv6_addresses(machine);
    let mut up = 0;
    for name in &names {
        if machine
            .line(&format!("sys/class/net/{name}/operstate"))
            .as_deref()
            == Some("up")
        {
            up += 1;
        }
        category.add(interface(machine, name, &addresses));
    }
    category.set_summary(match names.len() {
        0 => crate::locale::label("Network"),
        count => crate::locale::label_plural(
            "{count} interfaces · {up} up",
            count as u64,
            &[("count", &(count).to_string()), ("up", &(up).to_string())],
        ),
    });
    category
}

pub fn interfaces(machine: &Machine) -> Vec<String> {
    machine.entries("sys/class/net")
}

pub fn interface(
    machine: &Machine,
    name: &str,
    addresses: &BTreeMap<String, Vec<String>>,
) -> Group {
    let directory = format!("sys/class/net/{name}");
    let device = format!("{directory}/device");
    let kind = machine
        .number(&format!("{directory}/type"))
        .and_then(ids::network_kind);
    let wireless = machine.exists(&format!("{directory}/wireless"))
        || machine.exists(&format!("{directory}/phy80211"));
    let title = match (wireless, kind) {
        (true, _) => crate::locale::label_message_raw(
            "Wi-Fi interface {name}",
            &[("name", name)],
            format!("Wi-Fi interface {name}"),
        ),
        (false, Some(kind)) => crate::locale::label_message_raw(
            "{kind} interface {name}",
            &[("kind", kind), ("name", name)],
            format!("{kind} interface {name}"),
        ),
        (false, None) => crate::locale::label_message_raw(
            "Interface {name}",
            &[("name", name)],
            format!("Interface {name}"),
        ),
    };
    let state = machine.line(&format!("{directory}/operstate"));
    let mut group = Group::new(title, INTERFACE).noted(name.to_owned());
    group.row(crate::locale::label("Name"), name);
    group.toned(
        crate::locale::label("State"),
        state.clone().unwrap_or_else(|| "unknown".to_owned()),
        match state.as_deref() {
            Some("up") => Tone::Good,
            _ => Tone::Normal,
        },
    );
    group.maybe(
        crate::locale::label("Hardware address"),
        machine.line(&format!("{directory}/address")),
    );
    group.optional(
        crate::locale::label("Permanent address"),
        machine
            .line(&format!("{directory}/perm_address"))
            .filter(|address| address != "00:00:00:00:00:00"),
    );
    group.optional(
        crate::locale::label("Kind"),
        kind.map(crate::locale::Label::from).or_else(|| {
            machine.number(&format!("{directory}/type")).map(|kind| {
                crate::locale::label_message_raw(
                    "Type {kind}",
                    &[("kind", &(kind).to_string())],
                    format!("Type {kind}"),
                )
            })
        }),
    );
    group.maybe(
        crate::locale::label("MTU"),
        machine.number(&format!("{directory}/mtu")).map(|mtu| {
            crate::locale::label_message_raw(
                "{mtu} bytes",
                &[("mtu", &(mtu).to_string())],
                format!("{mtu} bytes"),
            )
        }),
    );
    group.optional(
        crate::locale::label("Carrier"),
        machine
            .flag(&format!("{directory}/carrier"))
            .map(|carrier| if carrier { "Link detected" } else { "No link" }.to_owned()),
    );
    group.optional(
        crate::locale::label("Link speed"),
        machine
            .signed(&format!("{directory}/speed"))
            .filter(|speed| *speed > 0)
            .map(|speed| format!("{speed} Mb/s")),
    );
    group.optional(
        crate::locale::label("Duplex"),
        machine
            .line(&format!("{directory}/duplex"))
            .filter(|duplex| duplex != "unknown"),
    );
    group.optional(
        crate::locale::label("Interface index"),
        machine
            .number(&format!("{directory}/ifindex"))
            .map(|index| index.to_string()),
    );
    group.optional(
        crate::locale::label("Transmit queue"),
        machine
            .number(&format!("{directory}/tx_queue_len"))
            .map(|length| {
                crate::locale::label_message_raw(
                    "{length} packets",
                    &[("length", &(length).to_string())],
                    format!("{length} packets"),
                )
            }),
    );
    group.optional(
        crate::locale::label("Part of"),
        machine.link_name(&format!("{directory}/master")),
    );
    group.optional(
        crate::locale::label("Driver"),
        machine.link_name(&format!("{device}/driver")),
    );
    group.optional(
        crate::locale::label("Firmware"),
        machine.line(&format!("{directory}/device/firmware_version")),
    );

    let identity = PciIdentity::read(machine, &device);
    if !identity.is_empty() {
        group.optional(
            crate::locale::label("Bus address"),
            machine.uevent_value(&format!("{device}/uevent"), "PCI_SLOT_NAME"),
        );
        group.optional(crate::locale::label("Vendor"), identity.vendor_text());
        group.optional(crate::locale::label("Device ID"), identity.pair_text());
        group.optional(crate::locale::label("Subsystem"), identity.subsystem_text());
        util::link_rows(&mut group, machine, &device);
    } else {
        // A USB adapter names itself in strings rather than in identifiers.
        group.optional(
            crate::locale::label("USB device"),
            machine.line(&format!("{device}/product")),
        );
        group.optional(
            crate::locale::label("USB manufacturer"),
            machine.line(&format!("{device}/manufacturer")),
        );
    }

    if let Some(addresses) = addresses.get(name) {
        group.maybe(
            crate::locale::label("IPv6 addresses"),
            util::list(addresses, 4),
        );
    }

    for (label, file, bytes) in [
        ("Received", "rx_bytes", true),
        ("Sent", "tx_bytes", true),
        ("Packets received", "rx_packets", false),
        ("Packets sent", "tx_packets", false),
        ("Receive errors", "rx_errors", false),
        ("Send errors", "tx_errors", false),
        ("Receive drops", "rx_dropped", false),
        ("Send drops", "tx_dropped", false),
    ] {
        let value = machine.number(&format!("{directory}/statistics/{file}"));
        group.optional(
            label,
            value.map(|value| {
                if bytes {
                    format::bytes(value)
                } else {
                    format::thousands(value)
                }
            }),
        );
    }
    group
}

/// Reads IPv6 addresses from /proc/net/if_inet6 (32 uncolonized hex digits followed by interface
/// name). IPv4 is intentionally omitted because Linux exposes IPv4 addresses only via sockets, not
/// /proc.
pub fn ipv6_addresses(machine: &Machine) -> BTreeMap<String, Vec<String>> {
    let mut addresses: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let Some(text) = machine.text("proc/net/if_inet6") else {
        return addresses;
    };
    for line in text.lines() {
        let fields: Vec<&str> = line.split_whitespace().collect();
        let [digits, _, prefix, .., name] = fields.as_slice() else {
            continue;
        };
        let Some(address) = expand_ipv6(digits) else {
            continue;
        };
        let prefix = u32::from_str_radix(prefix, 16).unwrap_or(0);
        addresses
            .entry((*name).to_owned())
            .or_default()
            .push(format!("{address}/{prefix}"));
    }
    addresses
}

fn expand_ipv6(digits: &str) -> Option<String> {
    if digits.len() != 32 || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let mut words = [0_u16; 8];
    for (index, word) in words.iter_mut().enumerate() {
        *word = u16::from_str_radix(&digits[index * 4..index * 4 + 4], 16).ok()?;
    }
    // RFC 5952 compression: collapse the longest run of two or more consecutive zero fields
    // (leftmost wins ties).
    let (mut best_start, mut best_len) = (0_usize, 0_usize);
    let mut index = 0;
    while index < words.len() {
        if words[index] != 0 {
            index += 1;
            continue;
        }
        let start = index;
        while index < words.len() && words[index] == 0 {
            index += 1;
        }
        let len = index - start;
        if len >= 2 && len > best_len {
            best_start = start;
            best_len = len;
        }
    }
    let mut out = String::new();
    let mut pos = 0;
    while pos < words.len() {
        if best_len >= 2 && pos == best_start {
            out.push_str("::");
            pos += best_len;
            continue;
        }
        if !out.is_empty() && !out.ends_with("::") {
            out.push(':');
        }
        out.push_str(&format!("{:x}", words[pos]));
        pos += 1;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::{category, expand_ipv6, interfaces, ipv6_addresses};
    use crate::report::Tone;
    use crate::scratch::{value, Scratch};

    fn wired(name: &str) -> Scratch {
        let scratch = Scratch::new(&format!("network-{name}"));
        let eth = "sys/class/net/enp1s0";
        scratch.write_under(
            eth,
            &[
                ("address", "02:00:00:00:00:01\n"),
                ("mtu", "1500\n"),
                ("operstate", "up\n"),
                ("carrier", "1\n"),
                ("speed", "1000\n"),
                ("duplex", "full\n"),
                ("type", "1\n"),
                ("ifindex", "2\n"),
                ("statistics/rx_bytes", "10737418240\n"),
                ("statistics/tx_bytes", "1073741824\n"),
                ("statistics/rx_packets", "9876543\n"),
                ("device/vendor", "0x8086\n"),
                ("device/device", "0x15f3\n"),
                ("device/uevent", "PCI_SLOT_NAME=0000:01:00.0\n"),
            ],
        );
        scratch.link(
            &format!("{eth}/device/driver"),
            "../../../bus/pci/drivers/igc",
        );

        let wlan = "sys/class/net/wlp2s0";
        scratch.write_under(
            wlan,
            &[
                ("operstate", "down\n"),
                ("address", "aa:bb:cc:dd:ee:ff\n"),
                ("type", "1\n"),
                ("speed", "-1\n"),
                ("duplex", "unknown\n"),
            ],
        );
        scratch.directory(&format!("{wlan}/phy80211"));

        scratch.write(
            "proc/net/if_inet6",
            "fe800000000000000a1b2c3d4e5f6071 02 40 20 80 enp1s0\n\
             00000000000000000000000000000001 01 80 10 80     lo\n",
        );
        scratch
    }

    #[test]
    fn every_interface_the_kernel_has_is_described() {
        let scratch = wired("all");
        let machine = scratch.machine();
        assert_eq!(interfaces(&machine), vec!["enp1s0", "wlp2s0"]);
        let category = category(&machine);
        assert_eq!(category.summary, "2 interfaces \u{b7} 1 up");
    }

    #[test]
    fn a_wired_interface_says_its_link_its_slot_and_what_has_crossed_it() {
        let scratch = wired("wired");
        let category = category(&scratch.machine());
        let eth = &category.groups[0];
        assert_eq!(eth.title, "Ethernet interface enp1s0");
        assert_eq!(value(eth, "State"), "up");
        assert_eq!(eth.rows[1].tone, Tone::Good);
        assert_eq!(value(eth, "Hardware address"), "02:00:00:00:00:01");
        assert_eq!(value(eth, "Link speed"), "1000 Mb/s");
        assert_eq!(value(eth, "Duplex"), "full");
        assert_eq!(value(eth, "Driver"), "igc");
        assert_eq!(value(eth, "Bus address"), "0000:01:00.0");
        assert_eq!(value(eth, "Vendor"), "Intel (0x8086)");
        assert_eq!(value(eth, "Received"), "10 GiB");
        assert_eq!(value(eth, "Packets received"), "9,876,543");
        assert_eq!(value(eth, "IPv6 addresses"), "fe80::a1b:2c3d:4e5f:6071/64");
    }

    #[test]
    fn an_interface_with_no_link_says_so_and_invents_no_speed() {
        let scratch = wired("down");
        let category = category(&scratch.machine());
        let wlan = &category.groups[1];
        assert_eq!(wlan.title, "Wi-Fi interface wlp2s0");
        assert_eq!(value(wlan, "State"), "down");
        assert_eq!(wlan.rows[1].tone, Tone::Normal);
        assert!(
            !wlan.rows.iter().any(|row| row.label == "Link speed"),
            "an interface with no link has no speed to state"
        );
        assert!(!wlan.rows.iter().any(|row| row.label == "Duplex"));
    }

    #[test]
    fn pci_network_links_are_read_only_while_the_adapter_is_awake() {
        for (state, expected) in [
            ("D3cold", "Not read while the device is asleep"),
            ("D0", "2.5 GT/s PCIe x4, of a possible 8.0 GT/s PCIe x4"),
        ] {
            let scratch = wired(state);
            scratch.write_under(
                "sys/class/net/enp1s0/device",
                &[
                    ("power_state", state),
                    ("current_link_speed", "2.5 GT/s PCIe\n"),
                    ("current_link_width", "4\n"),
                    ("max_link_speed", "8.0 GT/s PCIe\n"),
                    ("max_link_width", "4\n"),
                ],
            );
            let category = category(&scratch.machine());
            let eth = &category.groups[0];
            assert_eq!(value(eth, "Power state"), state);
            assert_eq!(value(eth, "Link"), expected);
        }
    }

    #[test]
    fn an_address_is_read_out_of_the_digits_proc_writes_it_as() {
        assert_eq!(
            expand_ipv6("fe800000000000000a1b2c3d4e5f6071").as_deref(),
            Some("fe80::a1b:2c3d:4e5f:6071")
        );
        assert_eq!(
            expand_ipv6("00000000000000000000000000000001").as_deref(),
            Some("::1")
        );
        assert_eq!(
            expand_ipv6("20010db8000000010000000000000002").as_deref(),
            Some("2001:db8:0:1::2"),
            "a single zero field stays explicit while the longer run compresses"
        );
        assert_eq!(
            expand_ipv6("20010db8000000000001000000000002").as_deref(),
            Some("2001:db8::1:0:0:2"),
            "ties compress the leftmost run"
        );
        assert_eq!(expand_ipv6("short"), None);
        assert_eq!(expand_ipv6(&"z".repeat(32)), None);
    }

    #[test]
    fn every_interfaces_addresses_are_kept_with_that_interface() {
        let scratch = wired("addresses");
        let addresses = ipv6_addresses(&scratch.machine());
        assert_eq!(addresses["enp1s0"].len(), 1);
        assert_eq!(addresses["lo"], vec!["::1/128"]);
    }

    #[test]
    fn a_machine_with_no_interfaces_has_no_network_page() {
        let scratch = Scratch::new("network-none");
        let category = category(&scratch.machine());
        assert!(category.groups.is_empty());
    }
}

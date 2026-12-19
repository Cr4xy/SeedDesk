//! Deliberately partial built-in table instead of bundling or depending on multi-megabyte
//! pci.ids/usb.ids; unknown IDs stay raw rather than guessed, and USB omits vendor/product tables
//! because USB devices report those strings directly.

pub fn pci_vendor(vendor: u32) -> Option<&'static str> {
    Some(match vendor & 0xffff {
        0x1000 => "Broadcom / LSI",
        0x1002 => "AMD (ATI)",
        0x1013 => "Cirrus Logic",
        0x1022 => "AMD",
        0x1033 => "NEC",
        0x1039 => "Silicon Integrated Systems",
        0x1043 => "ASUSTeK",
        0x104c => "Texas Instruments",
        0x1077 => "QLogic",
        0x106b => "Apple",
        0x1102 => "Creative Labs",
        0x1106 => "VIA Technologies",
        0x1179 => "Toshiba",
        0x1217 => "O2 Micro",
        0x1234 => "QEMU (Bochs graphics)",
        0x126f => "Silicon Motion",
        0x1274 => "Ensoniq",
        0x1344 => "Micron / Crucial",
        0x1414 => "Microsoft (Hyper-V)",
        0x1425 => "Chelsio",
        0x144d => "Samsung",
        0x14e4 => "Broadcom",
        0x1519 => "Kingston",
        0x15ad => "VMware",
        0x15b3 => "Mellanox / NVIDIA Networking",
        0x1631 => "Packard Bell",
        0x168c => "Qualcomm Atheros",
        0x1743 => "Peppercon",
        0x17cb => "Qualcomm",
        0x1849 => "ASRock",
        0x1969 => "Qualcomm Atheros (Attansic)",
        0x1987 => "Phison",
        0x197b => "JMicron",
        0x19a2 => "Emulex",
        0x1af4 => "Red Hat (virtio)",
        0x1b21 => "ASMedia",
        0x1b36 => "Red Hat (QEMU)",
        0x1b4b => "Marvell",
        0x1b73 => "Fresco Logic",
        0x1c58 => "HGST",
        0x1c5c => "SK hynix",
        0x1cc1 => "ADATA",
        0x1d0f => "Amazon",
        0x1d6a => "Aquantia / Marvell",
        0x1d94 => "Chengdu Haiguang",
        0x1de5 => "Eideticom",
        0x1e0f => "KIOXIA",
        0x1e4b => "MAXIO",
        0x1af3 => "Karpeles Lab",
        0x1912 => "Renesas",
        0x10de => "NVIDIA",
        0x10ec => "Realtek",
        0x10ee => "Xilinx",
        0x2646 => "Kingston",
        0x5853 => "XenSource",
        0x8086 => "Intel",
        0x9005 => "Adaptec",
        _ => return None,
    })
}

/// Names exact PCI (base, subclass[, interface]) codes and intentionally falls back to the base
/// class rather than returning None when a subclass is unknown.
pub fn pci_class(class: u32) -> String {
    let base = (class >> 16) & 0xff;
    let subclass = (class >> 8) & 0xff;
    let interface = class & 0xff;
    if let Some(exact) = pci_subclass(base, subclass, interface) {
        return exact.to_owned();
    }
    match pci_base_class(base) {
        Some(name) => name.to_owned(),
        None => format!("Class {base:02x}{subclass:02x}"),
    }
}

fn pci_subclass(base: u32, subclass: u32, interface: u32) -> Option<&'static str> {
    Some(match (base, subclass, interface) {
        (0x01, 0x00, _) => "SCSI storage controller",
        (0x01, 0x01, _) => "IDE controller",
        (0x01, 0x04, _) => "RAID controller",
        (0x01, 0x06, _) => "SATA controller",
        (0x01, 0x07, _) => "Serial Attached SCSI controller",
        (0x01, 0x08, 0x02) => "NVMe controller",
        (0x01, 0x08, _) => "Non-volatile memory controller",
        (0x02, 0x00, _) => "Ethernet controller",
        (0x02, 0x80, _) => "Network controller",
        (0x03, 0x00, _) => "VGA display controller",
        (0x03, 0x02, _) => "3D display controller",
        (0x03, 0x80, _) => "Display controller",
        (0x04, 0x00, _) => "Video device",
        (0x04, 0x01, _) => "Audio device",
        (0x04, 0x03, _) => "Audio device",
        (0x05, 0x00, _) => "RAM memory controller",
        (0x06, 0x00, _) => "Host bridge",
        (0x06, 0x01, _) => "ISA bridge",
        (0x06, 0x04, _) => "PCI bridge",
        (0x06, 0x80, _) => "Bridge",
        (0x07, 0x00, _) => "Serial controller",
        (0x08, 0x00, _) => "Interrupt controller",
        (0x08, 0x05, _) => "SD host controller",
        (0x08, 0x80, _) => "System peripheral",
        (0x09, 0x80, _) => "Input device controller",
        (0x0b, 0x40, _) => "Coprocessor",
        (0x0c, 0x00, _) => "FireWire controller",
        (0x0c, 0x03, 0x30) => "USB 3 (xHCI) controller",
        (0x0c, 0x03, 0x20) => "USB 2 (EHCI) controller",
        (0x0c, 0x03, _) => "USB controller",
        (0x0c, 0x05, _) => "SMBus controller",
        (0x0c, 0x80, _) => "Serial bus controller",
        (0x0d, 0x11, _) => "Bluetooth controller",
        (0x0d, 0x20, _) => "Wi-Fi controller",
        (0x0d, 0x80, _) => "Wireless controller",
        (0x10, 0x80, _) => "Encryption controller",
        (0x11, 0x80, _) => "Signal processing controller",
        (0x12, _, _) => "Processing accelerator",
        _ => return None,
    })
}

fn pci_base_class(base: u32) -> Option<&'static str> {
    Some(match base {
        0x00 => "Unclassified device",
        0x01 => "Storage controller",
        0x02 => "Network controller",
        0x03 => "Display controller",
        0x04 => "Multimedia controller",
        0x05 => "Memory controller",
        0x06 => "Bridge",
        0x07 => "Communication controller",
        0x08 => "System peripheral",
        0x09 => "Input device controller",
        0x0a => "Docking station",
        0x0b => "Processor",
        0x0c => "Serial bus controller",
        0x0d => "Wireless controller",
        0x0e => "Intelligent controller",
        0x0f => "Satellite communication controller",
        0x10 => "Encryption controller",
        0x11 => "Signal processing controller",
        0x12 => "Processing accelerator",
        0x13 => "Non-essential instrumentation",
        0x40 => "Coprocessor",
        0xff => "Unassigned class",
        _ => return None,
    })
}

pub fn usb_class(class: u32) -> Option<&'static str> {
    Some(match class {
        0x00 => "Stated by each interface",
        0x01 => "Audio",
        0x02 => "Communications",
        0x03 => "Human interface",
        0x05 => "Physical",
        0x06 => "Still imaging",
        0x07 => "Printer",
        0x08 => "Mass storage",
        0x09 => "Hub",
        0x0a => "Communications data",
        0x0b => "Smart card",
        0x0d => "Content security",
        0x0e => "Video",
        0x0f => "Personal healthcare",
        0x10 => "Audio/video",
        0x11 => "Billboard",
        0x12 => "USB Type-C bridge",
        0x3c => "I3C",
        0xdc => "Diagnostic",
        0xe0 => "Wireless controller",
        0xef => "Miscellaneous",
        0xfe => "Application specific",
        0xff => "Vendor specific",
        _ => return None,
    })
}

pub fn usb_speed(megabits: &str) -> String {
    let name = match megabits {
        "1.5" => Some("Low Speed, USB 1.0"),
        "12" => Some("Full Speed, USB 1.1"),
        "480" => Some("High Speed, USB 2.0"),
        "5000" => Some("SuperSpeed, USB 3.0"),
        "10000" => Some("SuperSpeed+, USB 3.1"),
        "20000" => Some("SuperSpeed+ 20 Gb/s, USB 3.2"),
        "40000" => Some("USB4"),
        _ => None,
    };
    match name {
        Some(name) => format!("{megabits} Mb/s ({name})"),
        None => format!("{megabits} Mb/s"),
    }
}

/// What kind of box the firmware says this is, from the SMBIOS chassis type.
pub fn chassis(kind: u64) -> Option<&'static str> {
    Some(match kind {
        1 => "Other",
        2 => "Unknown",
        3 => "Desktop",
        4 => "Low-profile desktop",
        5 => "Pizza box",
        6 => "Mini tower",
        7 => "Tower",
        8 => "Portable",
        9 => "Laptop",
        10 => "Notebook",
        11 => "Handheld",
        12 => "Docking station",
        13 => "All-in-one",
        14 => "Sub-notebook",
        15 => "Space-saving",
        16 => "Lunch box",
        17 => "Main server chassis",
        18 => "Expansion chassis",
        19 => "Sub-chassis",
        20 => "Bus expansion chassis",
        21 => "Peripheral chassis",
        22 => "RAID chassis",
        23 => "Rack-mount chassis",
        24 => "Sealed-case PC",
        25 => "Multi-system chassis",
        26 => "Compact PCI",
        27 => "Advanced TCA",
        28 => "Blade",
        29 => "Blade enclosure",
        30 => "Tablet",
        31 => "Convertible",
        32 => "Detachable",
        33 => "IoT gateway",
        34 => "Embedded PC",
        35 => "Mini PC",
        36 => "Stick PC",
        _ => return None,
    })
}

/// What kind of link one network interface is, from its `ARPHRD` type.
pub fn network_kind(kind: u64) -> Option<&'static str> {
    Some(match kind {
        1 => "Ethernet",
        24 => "FireWire",
        32 => "InfiniBand",
        512 => "SLIP",
        768 => "IP-in-IP tunnel",
        769 => "IPv6-in-IPv6 tunnel",
        772 => "Loopback",
        776 => "IPv6-in-IPv4 tunnel",
        778 => "GRE tunnel",
        801 => "Wi-Fi",
        823 => "IEEE 802.15.4",
        65534 => "Point-to-point (tun)",
        _ => return None,
    })
}

/// Curated, ordered ISA subset distilled from the ~200 /proc/cpuinfo flags (shown separately in
/// full) to summarize what the processor supports.
pub const NOTABLE_FLAGS: [(&str, &str); 24] = [
    ("mmx", "MMX"),
    ("sse", "SSE"),
    ("sse2", "SSE2"),
    ("ssse3", "SSSE3"),
    ("sse4_1", "SSE4.1"),
    ("sse4_2", "SSE4.2"),
    ("avx", "AVX"),
    ("avx2", "AVX2"),
    ("avx512f", "AVX-512"),
    ("avx512_bf16", "AVX-512 bfloat16"),
    ("avx_vnni", "AVX-VNNI"),
    ("amx_tile", "AMX"),
    ("aes", "AES-NI"),
    ("vaes", "VAES"),
    ("sha_ni", "SHA-NI"),
    ("pclmulqdq", "carry-less multiply"),
    ("rdrand", "RDRAND"),
    ("rdseed", "RDSEED"),
    ("fma", "FMA3"),
    ("f16c", "half-precision convert"),
    ("vmx", "Intel VT-x"),
    ("svm", "AMD-V"),
    ("hypervisor", "running under a hypervisor"),
    ("pku", "memory protection keys"),
];

#[cfg(test)]
mod tests {
    use super::{
        chassis, network_kind, pci_class, pci_vendor, usb_class, usb_speed, NOTABLE_FLAGS,
    };

    #[test]
    fn a_known_vendor_reads_as_its_name_and_an_unknown_one_says_nothing() {
        assert_eq!(pci_vendor(0x1002), Some("AMD (ATI)"));
        assert_eq!(pci_vendor(0x8086), Some("Intel"));
        assert_eq!(pci_vendor(0x1af4), Some("Red Hat (virtio)"));
        assert_eq!(pci_vendor(0xabcd), None);
        assert_eq!(
            pci_vendor(0x1_8086),
            Some("Intel"),
            "a vendor is the low sixteen bits however it was read"
        );
    }

    #[test]
    fn a_class_code_reads_as_exactly_as_the_table_can_manage() {
        assert_eq!(pci_class(0x0003_0000), "VGA display controller");
        assert_eq!(pci_class(0x0001_0802), "NVMe controller");
        assert_eq!(pci_class(0x0001_0801), "Non-volatile memory controller");
        assert_eq!(pci_class(0x000c_0330), "USB 3 (xHCI) controller");
        assert_eq!(
            pci_class(0x0002_0100),
            "Network controller",
            "an unknown subclass still names the kind of device"
        );
        assert_eq!(
            pci_class(0x0099_1200),
            "Class 9912",
            "and an unknown class reads as its own digits"
        );
    }

    #[test]
    fn a_usb_class_and_speed_read_as_what_they_are() {
        assert_eq!(usb_class(0x03), Some("Human interface"));
        assert_eq!(usb_class(0x09), Some("Hub"));
        assert_eq!(usb_class(0x42), None);
        assert_eq!(usb_speed("480"), "480 Mb/s (High Speed, USB 2.0)");
        assert_eq!(usb_speed("5000"), "5000 Mb/s (SuperSpeed, USB 3.0)");
        assert_eq!(
            usb_speed("2400"),
            "2400 Mb/s",
            "a speed nobody named is still a speed"
        );
    }

    #[test]
    fn the_firmware_says_what_kind_of_box_this_is() {
        assert_eq!(chassis(3), Some("Desktop"));
        assert_eq!(chassis(10), Some("Notebook"));
        assert_eq!(chassis(35), Some("Mini PC"));
        assert_eq!(chassis(99), None);
    }

    #[test]
    fn an_interface_type_reads_as_the_kind_of_link_it_is() {
        assert_eq!(network_kind(1), Some("Ethernet"));
        assert_eq!(network_kind(772), Some("Loopback"));
        assert_eq!(network_kind(801), Some("Wi-Fi"));
        assert_eq!(network_kind(4242), None);
    }

    #[test]
    fn the_notable_instruction_sets_are_named_once_each() {
        let mut flags: Vec<&str> = NOTABLE_FLAGS.iter().map(|(flag, _)| *flag).collect();
        flags.sort_unstable();
        let count = flags.len();
        flags.dedup();
        assert_eq!(flags.len(), count, "a flag is named twice");
        assert!(NOTABLE_FLAGS
            .iter()
            .all(|(flag, name)| !flag.is_empty() && !name.is_empty()));
    }
}

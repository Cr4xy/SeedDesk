//! Resolves USB device names from the system's usb.ids database (read by lsusb) for the approval
//! page. Falls back to numeric IDs alone when the file is absent or a device is unlisted.

use std::io::BufRead;
#[cfg(not(test))]
use std::{
    collections::BTreeMap,
    io::{BufReader, Read},
    sync::Mutex,
};

/// Where distributions install the database.
#[cfg(not(test))]
const DATABASES: [&str; 2] = ["/usr/share/misc/usb.ids", "/usr/share/hwdata/usb.ids"];
/// The most of a database read: several times the size of today's file.
#[cfg(not(test))]
const MAX_DATABASE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_NAME_CHARS: usize = 96;
/// The most devices remembered; an approval page names a handful.
#[cfg(not(test))]
const MAX_REMEMBERED: usize = 256;

/// The names found so far, including the devices found to have none.
#[cfg(not(test))]
static NAMES: Mutex<BTreeMap<(u16, u16), Option<String>>> = Mutex::new(BTreeMap::new());

/// The vendor's and the device's names, as the system's database gives them,
/// or the vendor's alone when it lists the vendor but not the device.
#[cfg(not(test))]
pub(super) fn name(vendor: u16, product: u16) -> Option<String> {
    let mut names = NAMES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(found) = names.get(&(vendor, product)) {
        return found.clone();
    }
    let found = DATABASES.iter().find_map(|path| {
        let file = std::fs::File::open(path).ok()?;
        name_in(
            BufReader::new(file.take(MAX_DATABASE_BYTES)),
            vendor,
            product,
        )
    });
    if names.len() < MAX_REMEMBERED {
        names.insert((vendor, product), found.clone());
    }
    found
}

/// The same, from the database a test set with [`with_database`], or none:
/// a test never depends on the database of the machine it runs on.
#[cfg(test)]
pub(super) fn name(vendor: u16, product: u16) -> Option<String> {
    TEST_DATABASE.with(|database| {
        database
            .borrow()
            .as_deref()
            .and_then(|database| name_in(database.as_bytes(), vendor, product))
    })
}

#[cfg(test)]
thread_local! {
    static TEST_DATABASE: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
pub(super) fn with_database<T>(database: &str, test: impl FnOnce() -> T) -> T {
    TEST_DATABASE.with(|current| *current.borrow_mut() = Some(database.to_owned()));
    let result = test();
    TEST_DATABASE.with(|current| *current.borrow_mut() = None);
    result
}

/// The name `database` gives the device, in the `usb.ids` layout: a vendor
/// line of four hex digits, two spaces and its name, followed by its devices,
/// each a tab, four hex digits, two spaces and its name.
fn name_in(database: impl BufRead, vendor: u16, product: u16) -> Option<String> {
    let mut vendor_name: Option<String> = None;
    for line in database.split(b'\n') {
        let line = line.ok()?;
        let line = String::from_utf8_lossy(&line);
        if let Some(entry) = line.strip_prefix('\t') {
            if let Some(vendor_name) = &vendor_name {
                if entry.starts_with('\t') {
                    continue;
                }
                if entry_id(entry) == Some(product) {
                    return Some(format!(
                        "{vendor_name} {}",
                        shown(entry_name(entry).unwrap_or_default())
                    ));
                }
            }
            continue;
        }
        if vendor_name.is_some() {
            // The vendor's devices ended without naming this one.
            break;
        }
        if entry_id(&line) == Some(vendor) {
            vendor_name = entry_name(&line).map(shown);
        }
    }
    vendor_name
}

fn entry_id(entry: &str) -> Option<u16> {
    let digits = entry.get(..4)?;
    if !digits.bytes().all(|byte| byte.is_ascii_hexdigit()) || entry.get(4..6) != Some("  ") {
        return None;
    }
    u16::from_str_radix(digits, 16).ok()
}

fn entry_name(entry: &str) -> Option<&str> {
    entry
        .get(6..)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

fn shown(name: &str) -> String {
    name.chars()
        .filter(|character| !character.is_control())
        .take(MAX_NAME_CHARS)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DATABASE: &str = "# A SeedDesk-authored excerpt in the usb.ids layout.\n\
        1234  First Vendor\n\
        \t0001  First Gadget\n\
        \t\t00  First Gadget interface\n\
        4a7e  Light Maker\n\
        \t02c1  Busy Lamp\n\
        \t02c2  Other Lamp\n\
        5678  Last Vendor\n\
        C 00  (Defined at Interface level)\n";

    #[test]
    fn a_listed_device_is_named_by_its_vendor_and_product() {
        assert_eq!(
            name_in(DATABASE.as_bytes(), 0x4a7e, 0x02c1).as_deref(),
            Some("Light Maker Busy Lamp")
        );
        assert_eq!(
            name_in(DATABASE.as_bytes(), 0x1234, 0x0001).as_deref(),
            Some("First Vendor First Gadget")
        );
    }

    #[test]
    fn an_unlisted_device_is_named_by_its_vendor_or_not_at_all() {
        assert_eq!(
            name_in(DATABASE.as_bytes(), 0x4a7e, 0x0bad).as_deref(),
            Some("Light Maker")
        );
        assert_eq!(
            name_in(DATABASE.as_bytes(), 0x5678, 0x0001).as_deref(),
            Some("Last Vendor")
        );
        assert_eq!(name_in(DATABASE.as_bytes(), 0x9999, 0x0001), None);
        // An interface line is never taken for a device.
        assert_eq!(
            name_in(DATABASE.as_bytes(), 0x1234, 0x0000).as_deref(),
            Some("First Vendor")
        );
        assert_eq!(name_in(&b""[..], 0x4a7e, 0x02c1), None);
    }

    #[test]
    fn a_name_is_shown_without_control_characters_and_bounded() {
        let database = format!("4a7e  Light\u{1b}[31m Maker\n\t02c1  {}\n", "x".repeat(500));
        let named = name_in(database.as_bytes(), 0x4a7e, 0x02c1).unwrap();
        assert!(!named.contains('\u{1b}'));
        assert!(named.chars().count() <= 2 * MAX_NAME_CHARS + 1);
    }
}

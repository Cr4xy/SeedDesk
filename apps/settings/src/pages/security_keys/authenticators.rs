//! Which FIDO authenticators are plugged in, as the kernel's hidraw class
//! lists them.
//!
//! `pamu2fcfg` registers the first authenticator it lists, so Settings starts
//! it only while none is attached and counts again once it returned
//! (`register`). Settings reads each device's report descriptor from sysfs,
//! the kernel's own world-readable copy, and never opens `/dev/hidraw*`.

use std::fs;
use std::io::{self, Read};
use std::path::Path;

pub const CLASS: &str = "/sys/class/hidraw";

/// The longest report descriptor HID allows is 4096 bytes; one more byte
/// read tells a longer file apart without reading it whole.
const MAXIMUM_DESCRIPTOR: u64 = 4097;

/// The usage page the FIDO Alliance registered for authenticators.
const FIDO_USAGE_PAGE: u32 = 0xF1D0;

/// Matches both Usage Page and 4-byte Usage items because libfido2 and hidapi differ; over-counting
/// safely refuses registration while under-counting could target the wrong key.
pub fn is_authenticator(descriptor: &[u8]) -> bool {
    let mut at = 0;
    while let Some(&prefix) = descriptor.get(at) {
        if prefix == 0xFE {
            // A long item: its size, its tag, then that many bytes of data.
            let Some(&size) = descriptor.get(at + 1) else {
                return false;
            };
            at += 3 + usize::from(size);
            if at > descriptor.len() {
                return false;
            }
            continue;
        }
        let size = match prefix & 0x03 {
            3 => 4,
            size => usize::from(size),
        };
        let Some(data) = descriptor.get(at + 1..at + 1 + size) else {
            return false;
        };
        let value = data
            .iter()
            .rev()
            .fold(0u32, |value, &byte| (value << 8) | u32::from(byte));
        match prefix & 0xFC {
            0x04 if value == FIDO_USAGE_PAGE => return true,
            0x08 if size == 4 && value >> 16 == FIDO_USAGE_PAGE => return true,
            _ => {}
        }
        at += 1 + size;
    }
    false
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Seen {
    /// This many FIDO authenticators, devices whose descriptor cannot be
    /// read included.
    Authenticators(usize),
    /// A device is attached whose descriptor file is missing, so Settings
    /// cannot tell what it is.
    Unknown,
}

/// Missing sysfs class means no hidraw driver (0 keys); missing report_descriptor with the device
/// dir present returns Unknown instead of 0 so sysfs changes fail closed.
pub fn attached(class: &Path) -> io::Result<Seen> {
    let entries = match fs::read_dir(class) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(Seen::Authenticators(0))
        }
        Err(error) => return Err(error),
    };
    let mut count = 0;
    let mut unknown = false;
    for entry in entries {
        let entry = entry?;
        if !entry.file_name().as_encoded_bytes().starts_with(b"hidraw") {
            continue;
        }
        let device = entry.path().join("device");
        match descriptor(&device.join("report_descriptor")) {
            Ok(descriptor) => count += usize::from(is_authenticator(&descriptor)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs::metadata(&device) {
                    // The device left while Settings looked.
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    _ => unknown = true,
                }
            }
            // A descriptor Settings cannot read may be an authenticator's.
            Err(_) => count += 1,
        }
    }
    Ok(if unknown {
        Seen::Unknown
    } else {
        Seen::Authenticators(count)
    })
}

fn descriptor(path: &Path) -> io::Result<Vec<u8>> {
    let mut descriptor = Vec::new();
    fs::File::open(path)?
        .take(MAXIMUM_DESCRIPTOR)
        .read_to_end(&mut descriptor)?;
    Ok(descriptor)
}

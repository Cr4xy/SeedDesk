//! Fixed-service raw HID grants. The caller supplies a pinned node and a USB
//! product declaration; only the service judges its kernel report descriptor.

use std::{
    fs, io,
    os::unix::fs::{FileTypeExt, OpenOptionsExt},
    path::Path,
};

use crate::desktop_protocol::SessionHidDevice;

const PACKAGE: &str = "/usr/lib/seeddesk/privileged_service/operations/hid_grant";

/// Any non-ENOENT marker selects the fixed service permanently without falling back to broker
/// mutation.
pub fn installed() -> bool {
    !matches!(fs::symlink_metadata(PACKAGE), Err(error) if error.kind() == io::ErrorKind::NotFound)
}

/// O_PATH never opens the HID driver or requires its read/write permissions.
/// Refuse symlinks and non-device nodes after pinning the inode.
pub fn pin(path: &Path) -> io::Result<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    if !file.metadata()?.file_type().is_char_device() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "HID node is not a character device",
        ));
    }
    Ok(file)
}

pub fn grant(node: &fs::File, product: SessionHidDevice) -> io::Result<()> {
    crate::hid_access::grant(node, product.vendor, product.product)
}

pub fn revoke(node: &fs::File, product: SessionHidDevice) -> io::Result<()> {
    crate::hid_access::revoke(node, product.vendor, product.product)
}

#[cfg(test)]
mod tests;

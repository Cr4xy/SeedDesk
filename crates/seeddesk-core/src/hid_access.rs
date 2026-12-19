//! Client of the installed safe-HID operations. The fixed service validates
//! the pinned node, account, active session and kernel report descriptor.
use std::{
    fs::File,
    io::{self, Read},
    os::fd::AsRawFd,
};

pub fn grant(node: &File, vendor: u16, product: u16) -> io::Result<()> {
    apply(40, node, vendor, product)
}
pub fn revoke(node: &File, vendor: u16, product: u16) -> io::Result<()> {
    apply(41, node, vendor, product)
}
fn apply(operation: u8, node: &File, vendor: u16, product: u16) -> io::Result<()> {
    let identity = u32::from(vendor) | u32::from(product) << 16;
    let mut stream =
        crate::privileged_service::request(operation, identity as i32, 0, &[node.as_raw_fd()])?;
    let mut reply = [0];
    stream.read_exact(&mut reply)?;
    match reply[0] {
        1 => Ok(()),
        2 if operation == 41 => Ok(()),
        2 => Err(io::Error::new(
            io::ErrorKind::NotFound,
            "The HID device was removed",
        )),
        3 | 5 => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "The host service refused access to this HID device",
        )),
        6 => Err(io::Error::other(
            "The host service could not change HID device access",
        )),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Invalid HID access reply from the host service",
        )),
    }
}

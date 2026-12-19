//! Native-compatible mount inspection, shared with filesystem transactions.
//! Parsing reads only the kernel table and never touches mounted storage.
pub use seeddesk_filesystem::scope::{unescape_mount, Mount, MountTable};

//! What Task Manager measures, without a window: the machine's monitors, its
//! disks and drives, the files they read and the one-line-per-second history
//! they keep.
//!
//! The window and the headless recorder Task Manager installs on another
//! machine both build on this crate, so both keep exactly the same history.
//! Nothing here reaches for anything but the kernel's files and the history's
//! own, which is what lets the recorder start on a server with no desktop
//! libraries at all.

#![forbid(unsafe_code)]

pub mod disks;
pub mod files;
pub mod history;
pub mod storage;
pub mod system;

//! SeedDesk's PipeWire client, shared by the desktop's screen-share producer
//! and the apps that show a camera.
//!
//! libpipewire is loaded at run time ([`ffi::Library::load`]) and only the
//! handful of calls SeedDesk makes is declared; no build host needs its
//! development files, and a host without the library is answered with an
//! error a caller can put into words rather than a program that cannot start.
//! The declarations follow PipeWire 1.0's public headers (`pipewire/stream.h`,
//! `pipewire/core.h`, `spa/pod`, `spa/buffer`, `spa/utils/hook.h`), whose
//! layouts every later 1.x release keeps.
//!
//! - [`ffi`]: the loaded library and the C layouts it is called with.
//! - [`pod`]: SPA pods built as words, and a bounded reader of the objects a
//!   peer sends back.
//! - [`video`]: raw video formats and their conversion into the order a
//!   window's pixels are kept in.
//! - [`camera`]: the consumer that shows one camera from a Camera portal
//!   remote.

pub mod camera;
pub mod ffi;
pub mod pod;
pub mod video;

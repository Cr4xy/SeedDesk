//! The machine's own sound server, spoken to directly.
//!
//! The sound server belongs to the machine rather than to any app. It is
//! started by the session, it runs as the desktop user, and every program
//! SeedDesk launches is handed its address, so that a browser, a media player
//! and every app reach the very same server and the same speakers. An app is
//! one more client of it, and nothing here is privileged: one socket in the
//! session's runtime directory, opened by a process already running as the
//! user who owns it.
//!
//! The protocol is PulseAudio's native one, which is the machine's sound
//! interface whichever server is answering — PipeWire ships `pipewire-pulse`
//! to speak it. It is spoken directly rather than through a library, for the
//! reason SeedDesk's own shell speaks it directly: what a mixer needs is a few
//! dozen commands and one notification, what playing a sound needs is three
//! commands and one notification, and a client of that size is smaller than
//! the dependency would be.
//!
//! # What is here
//!
//! - [`socket_path`] is where the server listens.
//! - [`wire`] is the tagged values every packet is written in, and
//!   [`Connection`] / [`NonblockingConnection`] one connection: the handshake,
//!   the credentials beside it, the questions and their answers.
//! - [`protocol`] is what the server says, read into [`protocol::DeviceInfo`],
//!   [`protocol::StreamInfo`], [`protocol::CardInfo`] and
//!   [`protocol::ServerInfo`], with the version ladder a mixer climbs down
//!   when a description cannot be read. [`Command`] is a change a mixer asks
//!   for, and [`Subject`] one list it asks to be described.
//! - [`Playback`] is one stream of sound into whatever the machine plays
//!   through. [`Player`] keeps one playing for as long as an app runs, fed by
//!   the app's own [`Feed`] — an instrument, a timeline — and finds the server
//!   again whenever it goes. [`Clip`] plays one sound to its end and stops the
//!   moment it is told to: a chime, an alarm.
//! - [`microphone`] records what the person says into their own microphone,
//!   kept in memory or handed on as it arrives.
//! - [`pcm`] is the one conversion between the floating-point samples an app
//!   works in and the sixteen-bit ones every output takes, and [`wav`] reads
//!   and writes the one sound file that is nothing but those samples.
//!
//! None of it ever runs on a window's own thread: a blocking [`Connection`]
//! uses a short read timeout on a thread whose only job is to follow the
//! server, and a [`NonblockingConnection`] multiplexes socket readiness with a
//! caller's own wakeup handle on its background thread.

mod address;
pub mod clip;
pub mod command;
pub mod connection;
pub mod diagnostics;
pub mod filter;
pub mod listening;
pub mod microphone;
pub mod pcm;
pub mod playback;
pub mod player;
pub mod protocol;
pub mod recording;
pub mod wav;
pub mod wire;

#[cfg(any(test, feature = "test-support"))]
pub mod test_server;

#[cfg(any(test, feature = "test-support"))]
pub mod test_microphone;

#[cfg(feature = "test-support")]
pub mod test_recording;

#[cfg(test)]
mod live;

pub use address::{socket_path, socket_path_in, unix_socket_in};
pub use clip::Clip;
pub use command::{Command, DeviceKind, StreamKind, Subject};
pub use connection::{Client, Connection, NonblockingConnection, Packet};
pub use playback::{Channels, Heard, Playback, StreamSpec};
pub use player::{ConnectionState, Feed, Player, Setup};

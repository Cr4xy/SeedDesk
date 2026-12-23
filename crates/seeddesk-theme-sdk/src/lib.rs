//! The SDK a Theme Bundle 2.0 WebAssembly module is written with.
//!
//! A world module exports up to three functions, which [`export_world!`]
//! declares:
//!
//! - `world_step` runs once per batch of events or wake-up. It alone sees
//!   [`events()`], may [`play_synth`] and says when it wants to run next
//!   ([`set_next_wake_ms`]); otherwise it sleeps until the next event.
//! - `world_render_output` draws one output from the state the last step
//!   left, with the `emit_*` functions and [`VectorPathBuilder`].
//! - `eval_window_lattice`, optional, bends one window ([`LatticeSlot`]).
//!
//! A window has one name everywhere: [`AnonymizedWindowRect::id`], the
//! `window_id` of every window [event](WorldEvent) and
//! [`WindowLatticeRequest::window_id_hash`], widened to `u64`
//! ([`WindowLatticeRequest::window_id`]), are the same number. So a world keeps
//! what it knows of a window, such as a spring that swings behind it, under
//! that number in `world_step`, and finds it again when it is asked to bend the
//! window. No two open windows share a name, and it says nothing about the
//! window or its program.
//!
//! State lives in a `static` [`WorldCell`]. Nothing here allocates, and
//! nothing needs `std`.
//!
//! The host checks everything it is given, so a refused call draws nothing
//! but harms nothing. Outside WebAssembly the same functions reach
//! [`mock::MockHost`], which keeps the sandbox's rules, so a theme's own tests
//! run its exports natively. Without the `mock-host` feature, native calls
//! answer as the sandbox does while no export runs.

#![no_std]

#[cfg(any(test, all(feature = "mock-host", not(target_arch = "wasm32"))))]
extern crate std;

mod abi;
mod audio;
mod cell;
mod chrome;
mod data_texture;
mod draw;
mod events;
pub mod ffi;
mod frame;
mod lattice;
#[cfg(all(feature = "mock-host", not(target_arch = "wasm32")))]
pub mod mock;
mod path;
mod world;

#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "mock-host", not(target_arch = "wasm32")))]
mod world_tests;

pub use abi::*;
pub use audio::{play_synth, SynthAnswer, SynthVoice, SynthWaveform};
pub use cell::WorldCell;
pub use chrome::{
    chrome_slot, chrome_slot_count, chrome_slots, emit_chrome_slot_group, ChromeSlot,
    ChromeSlotKind, ChromeSlots,
};
pub use data_texture::{write_data_texture, DataTextureWriter};
pub use draw::{
    asset_id, emit_background_text, emit_group, emit_image, emit_material_pass,
    emit_mesh3d_buffers, emit_mesh3d_quad, emit_rect, emit_sdf_box, material_id,
    measure_background_text, pack_rgba_u32, read_text_asset, read_whole_text_asset, rgba_u32,
    text_asset_len, unpack_rgba_u32, DecorationLayer, Group, Mesh3dDesc, Mesh3dLight, Mesh3dVertex,
    MeshPose, NodeId, Place, Rect,
};
pub use events::{event, event_count, events, Events, WorldEvent};
pub use frame::{
    accessibility, dt_ms, frame_seq, pointer_pos, pointer_vel, scale_factor, time_ms,
    viewport_origin, viewport_size, window_count, window_rect, windows, Accessibility,
    AnonymizedWindowRect,
};
pub use lattice::{
    lattice_target, LatticeAnswer, LatticeSlot, LatticeWriter, WindowLatticeMode,
    WindowLatticeRequest,
};
pub use path::{LineCap, LineJoin, PathCommand, PathStyle, Stroke, VectorPathBuilder};
pub use world::{set_idle, set_next_wake_ms};

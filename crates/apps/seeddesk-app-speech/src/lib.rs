//! Local Whisper speech recognition via RTen (16 kHz mono input, optional word timestamps for
//! Dictation and Video Editor). Models download on demand into [`store`] and verify against
//! published SHA-256 hashes; no audio leaves the computer.

pub mod align;
pub mod audio;
pub mod letters;
pub mod mel;
pub mod models;
pub mod store;
pub mod tokens;
pub mod whisper;

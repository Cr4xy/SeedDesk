//! Host path conventions (XDG base dirs, MIME associations, native package paths) shared across
//! test seal, core, and app storage; kept minimal (std, serde, whole-file writer) to prevent
//! cross-layer coupling.
pub mod associations;
pub mod base_directories;
pub mod package_paths;

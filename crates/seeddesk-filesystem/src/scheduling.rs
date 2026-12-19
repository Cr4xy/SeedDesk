//! Conservative scheduling classification; this grants no filesystem access.
use std::{
    fs,
    path::{Path, PathBuf},
};
pub const SESSION_FILESYSTEMS_DIRECTORY: &str = "/run/seeddesk-filesystems";

/// Keeps session paths and paths through local symlinks on I/O workers, inspecting ancestors
/// without following links (which may lead into disconnected mounts).
/// This is scheduling, not an access check, and later mutations can still change an ordinary local
/// path.
pub fn path_needs_worker(path: &Path) -> bool {
    if path.starts_with(SESSION_FILESYSTEMS_DIRECTORY)
        || !path.is_absolute()
        || path
            .components()
            .any(|part| part == std::path::Component::ParentDir)
    {
        return true;
    }
    let mut prefix = PathBuf::new();
    for part in path.components() {
        prefix.push(part);
        match fs::symlink_metadata(&prefix) {
            Ok(metadata) if metadata.file_type().is_symlink() => return true,
            Ok(_) => {}
            // A missing or inaccessible local ancestor cannot be followed
            // into a remote mount. Leave its ordinary local error path alone.
            Err(_) => return false,
        }
    }
    false
}

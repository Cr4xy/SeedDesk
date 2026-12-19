//! How chat placement ranks the filesystems a new chat's worktree may go to.

/// Prefer physically healthy filesystems before comparing projected room.
/// A prediction must never send a new chat to a low disk when a healthy one exists.
pub const HEALTHY_FREE_BYTES: u64 = 200 * 1024 * 1024 * 1024;
pub fn placement_rank(available: u64, projected: i128) -> (bool, i128) {
    (available >= HEALTHY_FREE_BYTES, projected)
}

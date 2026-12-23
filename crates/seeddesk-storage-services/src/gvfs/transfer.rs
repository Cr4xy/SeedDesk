//! Native read operations route exclusively through exact tracker endpoints.
use super::*;
use std::os::fd::OwnedFd;
pub fn enumerate(
    native: &Arc<Native>,
    object: ObjectRef,
    part: impl FnMut(Vec<Entry>),
) -> Enumeration {
    native_info::enumerate(native, object, part)
}
pub fn pull(native: &Arc<Native>, handle: Handle, source: ObjectRef, sink: Option<OwnedFd>) {
    native_pull::pull(native, handle, source, sink)
}
#[cfg(test)]
pub fn stage_progress_for_test(_bytes: i64, total: i64) -> Option<u64> {
    endpoint::progress_total(total as u64)
}

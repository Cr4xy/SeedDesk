//! Pure snapshot-to-native-object resolution; historical admission is browser-owned.
use crate::gvfs_protocol as wire;
use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf},
};
pub fn object_below(
    root: &Path,
    mount: &wire::MountHandle,
    path: &Path,
) -> Option<wire::ObjectRef> {
    let relative = path.strip_prefix(root).ok()?;
    let mut names = Vec::new();
    for part in relative.components() {
        let Component::Normal(name) = part else {
            return None;
        };
        names.push(name.to_str()?);
    }
    let object = wire::ObjectRef {
        mount: mount.clone(),
        relative_path: names.join("/"),
    };
    object.validate().ok()?;
    Some(object)
}

pub fn changeable_roots(snapshot: &wire::Snapshot) -> BTreeMap<PathBuf, wire::MountHandle> {
    if !snapshot
        .bridge
        .as_ref()
        .is_some_and(|bridge| !bridge.read_only)
    {
        return BTreeMap::new();
    }
    snapshot
        .mounts
        .iter()
        .filter(|mount| {
            mount.transport.changeable()
                && matches!(mount.readiness, wire::Readiness::Ready)
                && mount.capabilities.read_only_projection
        })
        .filter_map(|mount| Some((mount.actual_root.clone()?, mount.handle.clone())))
        .collect()
}

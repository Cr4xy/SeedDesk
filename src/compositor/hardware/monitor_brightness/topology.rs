use super::{Failure, MAX_TARGETS};
use crate::desktop_protocol::{DisplayMonitorIdentity, PhysicalOutputTarget};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::Read,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

/// Broker-private binding. A generation receives only the opaque control id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Binding {
    pub target: PhysicalOutputTarget,
    pub bus: u32,
    pub adapter: PathBuf,
    pub connector: PathBuf,
    pub connector_inode: (u64, u64),
    pub adapter_inode: (u64, u64),
    pub edid: Vec<u8>,
}

impl Binding {
    pub fn id(&self) -> String {
        // Revisions prevent a stale generation control from selecting a new
        // monitor on the same connector. Bus paths are never protocol data.
        format!(
            "ddc:{}:{}:{}:{}",
            self.target.name,
            self.target.incarnation,
            self.target.capability_revision,
            self.target.monitor_fingerprint.as_deref().unwrap_or("")
        )
    }
}

pub(super) trait Topology: Send {
    fn discover(&mut self, targets: &[PhysicalOutputTarget]) -> Result<Vec<Binding>, Failure>;
    fn validate(&mut self, binding: &Binding) -> Result<(), Failure>;
}

pub(super) struct LinuxTopology;

impl Topology for LinuxTopology {
    fn discover(&mut self, targets: &[PhysicalOutputTarget]) -> Result<Vec<Binding>, Failure> {
        discover_at(Path::new("/sys"), targets)
    }

    fn validate(&mut self, binding: &Binding) -> Result<(), Failure> {
        // Directly re-read the complete binding; no discovery of unrelated
        // adapters. Reused connector/adapter names are not the same object.
        let current = discover_at(Path::new("/sys"), std::slice::from_ref(&binding.target))?;
        if current.as_slice() != std::slice::from_ref(binding) {
            return Err(Failure::Changed);
        }
        Ok(())
    }
}

pub(super) fn external_connector(name: &str) -> bool {
    if name.len() > 128 || !name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return false;
    }
    let Some((card, connector)) = name.split_once('-') else {
        return false;
    };
    card.strip_prefix("card").is_some_and(decimal)
        && [
            "DP-", "HDMI-A-", "HDMI-B-", "DVI-D-", "DVI-I-", "DVI-A-", "VGA-",
        ]
        .iter()
        .any(|prefix| {
            connector.strip_prefix(prefix).is_some_and(|tail| {
                // MST paths can have multiple numeric components.
                tail.split('-').all(decimal)
            })
        })
}

fn decimal(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit())
}

fn read_bounded(path: &Path, maximum: usize) -> Result<Vec<u8>, Failure> {
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| Failure::Unavailable)?
        .take(maximum as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| Failure::Unavailable)?;
    if bytes.len() > maximum {
        return Err(Failure::Changed);
    }
    Ok(bytes)
}

fn inode(path: &Path) -> Result<(u64, u64), Failure> {
    let metadata = fs::metadata(path).map_err(|_| Failure::Unavailable)?;
    Ok((metadata.dev(), metadata.ino()))
}

fn binding_at(sys: &Path, target: &PhysicalOutputTarget) -> Result<Binding, Failure> {
    if !external_connector(&target.name)
        || target.incarnation == 0
        || target.capability_revision == 0
        || target.monitor_fingerprint.is_none()
    {
        return Err(Failure::Unavailable);
    }
    let connector = fs::canonicalize(sys.join("class/drm").join(&target.name))
        .map_err(|_| Failure::Unavailable)?;
    let devices = fs::canonicalize(sys.join("devices")).map_err(|_| Failure::Unavailable)?;
    if !connector.starts_with(&devices)
        || read_bounded(&connector.join("status"), 32)? != b"connected\n"
    {
        return Err(Failure::Changed);
    }
    let edid = read_bounded(&connector.join("edid"), 32768)?;
    if DisplayMonitorIdentity::from_edid(&edid).fingerprint()
        != target.monitor_fingerprint.as_deref()
    {
        return Err(Failure::Changed);
    }
    // The kernel's connector ddc link is the only discovery authority. No
    // i2c-N directory scan or fallback to a GPU's unrelated buses.
    let adapter = fs::canonicalize(connector.join("ddc")).map_err(|_| Failure::Unavailable)?;
    if !adapter.starts_with(&devices) {
        return Err(Failure::Changed);
    }
    let bus = adapter
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.strip_prefix("i2c-"))
        .filter(|number| decimal(number))
        .and_then(|number| number.parse::<u32>().ok())
        .filter(|bus| *bus < 256)
        .ok_or(Failure::Unavailable)?;
    let class_adapter =
        fs::canonicalize(sys.join("class/i2c-dev").join(format!("i2c-{bus}/device")))
            .map_err(|_| Failure::Unavailable)?;
    if class_adapter != adapter {
        return Err(Failure::Changed);
    }
    Ok(Binding {
        target: target.clone(),
        bus,
        connector_inode: inode(&connector)?,
        adapter_inode: inode(&adapter)?,
        adapter,
        connector,
        edid,
    })
}

pub(super) fn discover_at(
    sys: &Path,
    targets: &[PhysicalOutputTarget],
) -> Result<Vec<Binding>, Failure> {
    if targets.len() > MAX_TARGETS {
        return Err(Failure::Unavailable);
    }
    let mut names = BTreeSet::new();
    let mut bindings = Vec::new();
    for target in targets {
        if !names.insert(&target.name) {
            return Err(Failure::Changed);
        }
        if let Ok(binding) = binding_at(sys, target) {
            bindings.push(binding);
        }
    }
    // A shared adapter or identical EDID cannot establish the recipient.
    // Refuse both sides, including a duplicate outside the current inventory.
    // Only DRM connector attributes are read; no unrelated I2C bus is touched.
    let mut buses = BTreeMap::<u32, usize>::new();
    let mut fingerprints = BTreeMap::<String, usize>::new();
    let entries = fs::read_dir(sys.join("class/drm")).map_err(|_| Failure::Unavailable)?;
    for (index, entry) in entries.enumerate() {
        if index >= 4096 {
            return Err(Failure::Unavailable);
        }
        let entry = entry.map_err(|_| Failure::Unavailable)?;
        let name = entry.file_name();
        let Some(name) = name.to_str().filter(|name| external_connector(name)) else {
            continue;
        };
        let path = sys.join("class/drm").join(name);
        if read_bounded(&path.join("status"), 32).ok().as_deref() != Some(b"connected\n") {
            continue;
        }
        if let Ok(edid) = read_bounded(&path.join("edid"), 32768) {
            if let Some(fingerprint) = DisplayMonitorIdentity::from_edid(&edid).fingerprint() {
                *fingerprints.entry(fingerprint.into()).or_default() += 1;
            }
        }
        if let Ok(adapter) = fs::canonicalize(path.join("ddc")) {
            if let Some(bus) = adapter
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("i2c-"))
                .and_then(|bus| bus.parse::<u32>().ok())
            {
                *buses.entry(bus).or_default() += 1;
            }
        }
    }
    bindings.retain(|binding| {
        buses.get(&binding.bus) == Some(&1)
            && binding
                .target
                .monitor_fingerprint
                .as_ref()
                .is_some_and(|fingerprint| fingerprints.get(fingerprint) == Some(&1))
    });
    Ok(bindings)
}

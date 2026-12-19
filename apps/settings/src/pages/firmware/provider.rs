//! Drives Firmware operations over Service with no background activity: reads on show, refreshes on
//! Check, updates on Update.
//! fwupd downloads and verifies all catalogues and archives; this page fetches nothing itself.

use super::fwupd::{updatable, Service};
use super::model::{Failure, Operation, Progress, Snapshot};

/// Every updatable device, with the update offered for it and how its last
/// update went. A device whose offers cannot be read is still listed.
pub fn snapshot(service: &mut dyn Service) -> Result<Snapshot, Failure> {
    let mut devices: Vec<_> = service.devices()?.into_iter().filter(updatable).collect();
    // fwupd refusing to say something about one device leaves that device
    // without it; losing fwupd altogether ends the reading.
    let tolerated = |failure: Failure| match failure {
        Failure::Refused(_) | Failure::PermissionDenied | Failure::InvalidReply => Ok(()),
        other => Err(other),
    };
    for device in &mut devices {
        match service.upgrades(&device.id) {
            Ok(releases) => device.update = releases.into_iter().next(),
            Err(failure) => tolerated(failure)?,
        }
        match service.last_result(&device.id) {
            Ok(last) => device.last = last,
            Err(failure) => tolerated(failure)?,
        }
    }
    Ok(Snapshot { devices })
}

pub fn run(
    operation: &Operation,
    service: &mut dyn Service,
    progress: &mut dyn FnMut(Progress),
) -> Result<Snapshot, Failure> {
    match operation {
        Operation::Read => {}
        // A press asks for a fresh catalogue whatever its age.
        Operation::Check => service.client(&["refresh", "--force"], progress)?,
        Operation::Update { device, version } => {
            // The press names the release it was made on. A catalogue or a
            // device that changed since then is shown again, not acted on.
            let shown = snapshot(service)?;
            shown
                .devices
                .iter()
                .find(|candidate| &candidate.id == device)
                .and_then(|candidate| candidate.update.as_ref())
                .filter(|release| &release.version == version)
                .ok_or(Failure::Changed)?;
            service.client(&["update", device.as_str()], progress)?;
        }
    }
    snapshot(service)
}

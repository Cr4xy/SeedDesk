//! The list, the approvals record and the approved theme modules as one
//! change left them.
//!
//! An approval replaces three files, one after another, under
//! [`LockPurpose::ConfigurationWrite`]: the modules, the record, the list. Any
//! of them is whole at any moment, but a reader of more than one could meet
//! the files of two different approvals in between, and take an approved
//! commit for one nobody approved. Whatever decides on more than one of them
//! reads them here, under that lock.
//!
//! The lock is held for the reads alone and is always the innermost: nothing
//! that holds it takes another.

use crate::{
    approvals::{self, Approvals, ApprovalsError},
    configuration::{self, Configuration, ConfigurationError},
    locations::Locations,
    lock::{self, LockPurpose, Wait},
};
use std::io;

#[derive(Debug)]
pub struct Snapshot {
    pub configuration: Result<Configuration, ConfigurationError>,
    pub approvals: Result<Approvals, ApprovalsError>,
    /// Whether the modules' own file could be read. Unreadable, it approves
    /// none.
    pub theme_modules: Result<(), ApprovalsError>,
    /// Whether the file of the themes granted sight of the screen could be
    /// read. Unreadable, it grants nothing.
    pub theme_sight: Result<(), ApprovalsError>,
}

pub fn read(locations: &Locations, wait: Wait) -> io::Result<Option<Snapshot>> {
    let path = lock::configuration_lock(locations);
    // Every writer makes the lock's file first, so without one there is
    // nothing to be torn, and a reader makes nothing.
    let _held = if path.try_exists()? {
        match lock::acquire(&path, LockPurpose::ConfigurationWrite, wait)? {
            Some(held) => Some(held),
            None => return Ok(None),
        }
    } else {
        None
    };
    let modules = approvals::read_theme_modules(locations);
    let sight = approvals::read_theme_sight(locations);
    let approvals = approvals::read_file(&locations.approvals());
    Ok(Some(Snapshot {
        configuration: configuration::read(locations),
        approvals: approvals.map(|approvals| {
            let approvals = match &modules {
                Ok(modules) => approvals.with_theme_modules(modules),
                Err(_) => approvals,
            };
            match &sight {
                Ok(sight) => approvals.with_theme_sight(sight),
                Err(_) => approvals,
            }
        }),
        theme_modules: modules.map(|_| ()),
        theme_sight: sight.map(|_| ()),
    }))
}

pub fn read_whole(locations: &Locations) -> io::Result<Snapshot> {
    Ok(read(locations, Wait::Yes)?.expect("waiting for the lock takes it"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{capabilities::RepositoryCapabilitySummary, name::RepositoryName};
    use std::collections::BTreeMap;

    #[test]
    fn a_snapshot_is_never_taken_in_the_middle_of_a_change() {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        let empty = read_whole(&locations).unwrap();
        assert!(empty.configuration.unwrap().repositories.is_empty());
        assert!(!locations.locks().exists(), "reading nothing makes nothing");
        let name = configuration::add(&locations, "https://example.invalid/themes.git", None)
            .unwrap()
            .name;
        let profile = RepositoryCapabilitySummary {
            themes: vec!["neon".to_owned()],
            theme_modules: BTreeMap::from([("neon".to_owned(), "b".repeat(64))]),
            theme_effects: ["neon".to_owned()].into(),
            ..Default::default()
        }
        .risk_profile();
        let commit = "a".repeat(40);
        let sighted = ["neon".to_owned()].into();
        configuration::approve_commit_with_profile(
            &locations, &name, &commit, &profile, &sighted, 1,
        )
        .unwrap();
        let held = lock::acquire(
            &lock::configuration_lock(&locations),
            LockPurpose::ConfigurationWrite,
            Wait::Yes,
        )
        .unwrap();
        assert!(read(&locations, Wait::No).unwrap().is_none());
        drop(held);
        let snapshot = read(&locations, Wait::No).unwrap().unwrap();
        let record = |approvals: &Approvals, name: &RepositoryName| {
            approvals.repository(name).unwrap().clone()
        };
        assert_eq!(
            record(&snapshot.approvals.unwrap(), &name).theme_modules,
            profile.theme_modules
        );
        assert!(snapshot.theme_modules.is_ok());
        let approvals = read_whole(&locations).unwrap().approvals.unwrap();
        assert_eq!(record(&approvals, &name).theme_sight, sighted);
        seeddesk_atomic_file::write(locations.theme_sight(), "not a file").unwrap();
        let snapshot = read_whole(&locations).unwrap();
        assert!(snapshot.theme_sight.is_err());
        assert!(record(&snapshot.approvals.unwrap(), &name)
            .theme_sight
            .is_empty());
        seeddesk_atomic_file::write(locations.theme_modules(), "not a file").unwrap();
        let snapshot = read_whole(&locations).unwrap();
        assert!(snapshot.theme_modules.is_err());
        assert!(record(&snapshot.approvals.unwrap(), &name)
            .theme_modules
            .is_empty());
    }
}

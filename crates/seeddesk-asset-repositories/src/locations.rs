//! Where the configuration and the store are.

use crate::name::RepositoryName;
use std::{
    io,
    path::{Path, PathBuf},
};

pub const CONFIGURATION_UNDER_HOME: &str = ".config/seeddesk/app-repositories.json";

/// The sign-ins taken out of repository addresses, beside the configuration.
const CREDENTIALS_FILE: &str = "app-repository-credentials.json";

// The capability approvals recorded for external repositories, beside the
// configuration, are named by their format's own crate.
use seeddesk_asset_approvals::{
    approvals::APPROVALS_FILE, theme_modules::THEME_MODULES_FILE, theme_sight::THEME_SIGHT_FILE,
};

/// Must match assetRepositoryStore in sdscheduler/src/host.cpp.
pub const STORE_UNDER_HOME: &str = ".local/share/seeddesk/app-repositories";

/// Each repository's apps' private homes, one directory per repository,
/// below the home directory: what the app sandbox makes each app's `$HOME`.
pub const APP_DATA_UNDER_HOME: &str = ".local/share/seeddesk/app-data";

const STATUS_FILE: &str = ".status.json";
const LOCKS: &str = ".locks";
const HOLDS: &str = ".holds";
/// Clones being made and clones being retired, inside the store.
const STAGING: &str = ".staging";
const INSTALLED: &str = ".installed";
const REMOVALS: &str = ".removals";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locations {
    home: PathBuf,
    configuration: PathBuf,
    store: PathBuf,
}

impl Locations {
    /// The locations of the user whose home directory is `home`. Tests give a
    /// temporary directory; every program of a session gives the same home.
    pub fn under_home(home: &Path) -> Self {
        Self {
            home: home.to_owned(),
            configuration: home.join(CONFIGURATION_UNDER_HOME),
            store: home.join(STORE_UNDER_HOME),
        }
    }

    pub fn of_this_user() -> io::Result<Self> {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|home| home.is_absolute())
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    "HOME does not name an absolute directory",
                )
            })?;
        Ok(Self::under_home(&home))
    }

    pub fn home(&self) -> &Path {
        &self.home
    }

    pub fn configuration(&self) -> &Path {
        &self.configuration
    }

    /// The directory the configuration file is in, which is what watches it:
    /// a configuration is replaced whole, by a rename into this directory.
    pub fn configuration_directory(&self) -> &Path {
        self.configuration.parent().unwrap_or(Path::new("/"))
    }

    /// The sign-ins kept for repositories reached over HTTP or HTTPS, in the
    /// configuration's owner-only folder.
    pub fn credentials(&self) -> PathBuf {
        self.configuration_directory().join(CREDENTIALS_FILE)
    }

    /// The capability approvals kept for external repositories, in the
    /// configuration's owner-only folder.
    pub fn approvals(&self) -> PathBuf {
        self.configuration_directory().join(APPROVALS_FILE)
    }

    pub fn theme_modules(&self) -> PathBuf {
        self.configuration_directory().join(THEME_MODULES_FILE)
    }

    /// The themes granted sight of the screen with those, in the same folder.
    pub fn theme_sight(&self) -> PathBuf {
        self.configuration_directory().join(THEME_SIGHT_FILE)
    }

    /// Decisions on individual theme requests, independent of app approvals.
    pub fn theme_permissions(&self) -> PathBuf {
        self.home
            .join(seeddesk_asset_approvals::theme_permissions::UNDER_HOME)
    }

    pub fn store(&self) -> &Path {
        &self.store
    }

    pub fn clone_directory(&self, name: &RepositoryName) -> PathBuf {
        self.store.join(name.as_str())
    }

    pub fn status_file(&self) -> PathBuf {
        self.store.join(STATUS_FILE)
    }

    pub fn locks(&self) -> PathBuf {
        self.store.join(LOCKS)
    }

    pub fn holds_directory(&self, name: &RepositoryName) -> PathBuf {
        self.store.join(HOLDS).join(name.as_str())
    }

    /// Where clones are made before they take their name, and where retired
    /// clones wait to be deleted. It is inside the store, so both moves are
    /// renames within one filesystem.
    pub fn staging(&self) -> PathBuf {
        self.store.join(STAGING)
    }

    pub fn installed(&self) -> PathBuf {
        self.store.join(INSTALLED)
    }

    /// What is installed from the repository called `name`: the record of its
    /// apps and the last good build of each.
    pub fn installation_directory(&self, name: &RepositoryName) -> PathBuf {
        self.installed().join(name.as_str())
    }

    pub fn removals(&self) -> PathBuf {
        self.store.join(REMOVALS)
    }

    /// What the person confirmed deleting with the clone of the repository
    /// called `name`, taken off the list ([`crate::local_work`]).
    pub fn removal_record(&self, name: &RepositoryName) -> PathBuf {
        self.removals().join(format!("{name}.json"))
    }

    /// Where the apps of the repository called `name` keep what they save,
    /// whichever repository of that name they came from: the folder outlives
    /// the repository's removal.
    pub fn app_data_directory(&self, name: &RepositoryName) -> PathBuf {
        self.home.join(APP_DATA_UNDER_HOME).join(name.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_store_entry_of_its_own_starts_with_a_dot_so_no_clone_can_meet_one() {
        let locations = Locations::under_home(Path::new("/home/person"));
        assert_eq!(
            locations.configuration(),
            Path::new("/home/person/.config/seeddesk/app-repositories.json")
        );
        assert_eq!(
            locations.configuration_directory(),
            Path::new("/home/person/.config/seeddesk")
        );
        assert_eq!(
            locations.credentials(),
            Path::new("/home/person/.config/seeddesk/app-repository-credentials.json")
        );
        assert_eq!(
            locations.approvals(),
            Path::new("/home/person/.config/seeddesk/app-repository-approvals.json")
        );
        let store = Path::new("/home/person/.local/share/seeddesk/app-repositories");
        assert_eq!(locations.store(), store);
        let name = RepositoryName::parse("apps").unwrap();
        assert_eq!(locations.clone_directory(&name), store.join("apps"));
        assert_eq!(
            locations.app_data_directory(&name),
            Path::new("/home/person/.local/share/seeddesk/app-data/apps")
        );
        for own in [
            locations.status_file(),
            locations.locks(),
            locations.staging(),
            locations.holds_directory(&name),
            locations.installation_directory(&name),
            locations.removal_record(&name),
        ] {
            let first = own.strip_prefix(store).unwrap().components().next();
            let first = first.unwrap().as_os_str().to_str().unwrap().to_owned();
            assert!(first.starts_with('.'), "{}", own.display());
        }
    }
}

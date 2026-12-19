//! Which other apps with network access share a message channel with an app.
//!
//! An `app_ipc` channel connects every app of every configured repository
//! that declares it, whatever network each has. An app approved without
//! network keeps its data in only as long as no app with network listens on
//! one of its channels, so the approval page and the Quarantine card name
//! each such app beside it.
//!
//! The apps compared with are those installed from every configured
//! repository, as their installed builds declare them, and, for the
//! repository under review, the apps of the commit shown, which replace that
//! repository's installed ones.

use crate::{
    configuration,
    installation::{self, Installation},
    AppCapabilities, Locations, NetworkCapability, RepositoryName, RepositoryRiskProfile,
};
use std::collections::BTreeSet;

/// One app that has network access and declares message channels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NetworkedApp {
    pub repository: String,
    pub id: String,
    pub channels: BTreeSet<String>,
}

/// One channel an app shares with an app that has network access.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct ChannelPeer {
    pub channel: String,
    pub app: String,
}

#[must_use]
pub fn reaches_network(capabilities: &AppCapabilities) -> bool {
    capabilities.host_access || capabilities.network != NetworkCapability::None
}

/// Whether an app with `capabilities` is held to less than the internet, so
/// that what it shares on a channel can leave through another app.
#[must_use]
pub fn held_from_internet(capabilities: &AppCapabilities) -> bool {
    !capabilities.host_access && capabilities.network != NetworkCapability::Internet
}

fn networked(repository: &str, id: &str, capabilities: &AppCapabilities) -> Option<NetworkedApp> {
    (reaches_network(capabilities) && !capabilities.app_ipc.is_empty()).then(|| NetworkedApp {
        repository: repository.to_owned(),
        id: id.to_owned(),
        channels: capabilities.app_ipc.iter().cloned().collect(),
    })
}

/// The apps of `profile`, the commit shown for `repository`, that have
/// network access and declare a channel.
#[must_use]
pub fn of_profile(repository: &str, profile: &RepositoryRiskProfile) -> Vec<NetworkedApp> {
    profile
        .apps
        .values()
        .filter_map(|app| networked(repository, &app.id, &app.capabilities))
        .collect()
}

/// The apps of `installation`, what is installed from the repository `name`,
/// that have network access and declare a channel, as their installed builds
/// declare them.
#[must_use]
pub fn of_installation(
    locations: &Locations,
    name: &RepositoryName,
    installation: &Installation,
) -> Vec<NetworkedApp> {
    installation
        .installed()
        .filter_map(|(id, application)| {
            let asks = installation::installed_asks(locations, name, id, application)?;
            networked(name.as_str(), id, &asks.capabilities)
        })
        .collect()
}

/// The apps installed from every configured repository but `except` that have
/// network access and declare a channel. A repository whose records cannot
/// be read adds none.
#[must_use]
pub fn installed(locations: &Locations, except: Option<&RepositoryName>) -> Vec<NetworkedApp> {
    let Ok(configuration) = configuration::read(locations) else {
        return Vec::new();
    };
    configuration
        .repositories
        .iter()
        .filter(|entry| Some(&entry.name) != except)
        .filter_map(|entry| {
            let installation = installation::read(locations, &entry.name).ok()??;
            Some(of_installation(locations, &entry.name, &installation))
        })
        .flatten()
        .collect()
}

/// The channels the app `id` of `repository`, declaring `capabilities`,
/// shares with each other app of `others`, when it is itself held from the
/// internet; sorted, each pair once.
#[must_use]
pub fn peers(
    repository: &str,
    id: &str,
    capabilities: &AppCapabilities,
    others: &[NetworkedApp],
) -> Vec<ChannelPeer> {
    if !held_from_internet(capabilities) {
        return Vec::new();
    }
    let mut peers = BTreeSet::new();
    for channel in &capabilities.app_ipc {
        for other in others {
            if (other.repository != repository || other.id != id)
                && other.channels.contains(channel)
            {
                peers.insert(ChannelPeer {
                    channel: channel.clone(),
                    app: other.id.clone(),
                });
            }
        }
    }
    peers.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::configuration::{Configuration, RepositoryEntry, RepositoryTrust};
    use crate::installation::InstalledApplication;
    use crate::lock::{self, LockPurpose, Wait};

    fn capabilities(network: NetworkCapability, channels: &[&str]) -> AppCapabilities {
        AppCapabilities {
            network,
            app_ipc: channels
                .iter()
                .map(|channel| (*channel).to_owned())
                .collect(),
            ..AppCapabilities::default()
        }
    }

    fn install(locations: &Locations, repository: &str, apps: &[(&str, &str, AppCapabilities)]) {
        let name = RepositoryName::parse(repository).unwrap();
        let commit = "a".repeat(40);
        let kept = "0123456789abcdef";
        let held = lock::acquire(
            &lock::installation_lock(locations),
            LockPurpose::Installation,
            Wait::No,
        )
        .unwrap()
        .unwrap();
        let mut installation = Installation::default();
        let mut entries = Vec::new();
        for (id, title, capabilities) in apps {
            installation.applications.insert(
                (*id).to_owned(),
                InstalledApplication {
                    title: (*title).to_owned(),
                    build: commit.clone(),
                    build_inputs: None,
                    installed_inputs: None,
                    kept: kept.to_owned(),
                    installed: Some(commit.clone()),
                    offered: true,
                },
            );
            entries.push(serde_json::json!({
                "id": id,
                "title": title,
                "capabilities": capabilities,
            }));
        }
        let directory = installation::builds(locations, &name).join(kept);
        std::fs::create_dir_all(&directory).unwrap();
        seeddesk_atomic_file::write(
            directory.join("catalog.json"),
            serde_json::json!({ "build_id": commit, "applications": entries }).to_string(),
        )
        .unwrap();
        installation::write(locations, &name, &mut installation, &held).unwrap();
    }

    fn configure(locations: &Locations, repositories: &[&str]) {
        let configuration = Configuration {
            repositories: repositories
                .iter()
                .map(|name| RepositoryEntry {
                    name: RepositoryName::parse(name).unwrap(),
                    url: format!("https://example.com/{name}.git"),
                    branch: None,
                    trust: RepositoryTrust::External,
                    approved_commit: None,
                })
                .collect(),
        };
        std::fs::create_dir_all(locations.configuration().parent().unwrap()).unwrap();
        seeddesk_atomic_file::write(
            locations.configuration(),
            configuration::render(&configuration),
        )
        .unwrap();
    }

    #[test]
    fn an_offline_app_is_told_which_installed_apps_with_network_share_its_channels() {
        let home = tempfile::tempdir().unwrap();
        let locations = Locations::under_home(home.path());
        configure(&locations, &["ledger", "sync"]);
        install(
            &locations,
            "sync",
            &[
                (
                    "uploader",
                    "Uploader",
                    capabilities(NetworkCapability::Internet, &["books", "other"]),
                ),
                (
                    "mirror",
                    "Mirror",
                    capabilities(
                        NetworkCapability::Domains {
                            domains: vec!["api.example.com".to_owned()],
                        },
                        &["books"],
                    ),
                ),
                (
                    "viewer",
                    "Viewer",
                    capabilities(NetworkCapability::None, &["books"]),
                ),
            ],
        );
        // The repository under review is compared through its shown commit.
        install(
            &locations,
            "ledger",
            &[(
                "old",
                "Old Ledger",
                capabilities(NetworkCapability::Internet, &["books"]),
            )],
        );
        let ledger = RepositoryName::parse("ledger").unwrap();
        let others = installed(&locations, Some(&ledger));
        let books = capabilities(NetworkCapability::None, &["books"]);
        assert_eq!(
            peers("ledger", "books", &books, &others),
            [
                ChannelPeer {
                    channel: "books".to_owned(),
                    app: "mirror".to_owned()
                },
                ChannelPeer {
                    channel: "books".to_owned(),
                    app: "uploader".to_owned()
                },
            ]
        );
        assert!(peers(
            "ledger",
            "books",
            &capabilities(NetworkCapability::Internet, &["books"]),
            &others
        )
        .is_empty());
        assert!(peers(
            "ledger",
            "books",
            &capabilities(NetworkCapability::None, &["private"]),
            &others
        )
        .is_empty());
        assert_eq!(installed(&locations, None).len(), 3);
    }

    #[test]
    fn an_app_is_never_its_own_peer() {
        let own = capabilities(NetworkCapability::None, &["books"]);
        let others = vec![NetworkedApp {
            repository: "ledger".to_owned(),
            id: "books".to_owned(),
            channels: BTreeSet::from(["books".to_owned()]),
        }];
        assert!(peers("ledger", "books", &own, &others).is_empty());
        assert_eq!(peers("ledger", "notes", &own, &others).len(), 1);
    }
}

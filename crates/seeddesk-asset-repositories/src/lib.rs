//! The Asset Repositories configuration, and the clones SeedDesk keeps for it.
//!
//! A person adds Git repositories of apps on the Asset Repositories page of Settings.
//! Saving one is their consent to build and run that repository's code. The
//! Mutator's guardian then keeps one ordinary clone of each, checked out on
//! its branch, and fetches it now and then; later, chats open worktrees in
//! those clones, installs build from them, and landings move them.
//!
//! Which repositories exist is the person's own configuration on this machine
//! and nothing else: the SeedDesk tree names none of them. Everything here is
//! per user and shared by every SeedDesk checkout that user runs:
//!
//! - `~/.config/seeddesk/app-repositories.json`, the [`configuration`]: for
//!   each repository its name, address, optionally its branch, and its
//!   trust — developed together with SeedDesk, or external with the one
//!   commit the person approved;
//! - `~/.config/seeddesk/app-repository-credentials.json`, the
//!   [`credentials`]: the sign-ins taken out of those addresses, handed to Git
//!   by a credential helper;
//! - `~/.config/seeddesk/app-repository-approvals.json`, the [`approvals`]:
//!   the capability snapshots approved for external repositories, and beside
//!   it `app-repository-theme-modules.json`, the theme programs approved with
//!   them. That folder
//!   and those files, like the status, are readable only by the person's
//!   account ([`private_files`]).
//! - `~/.local/share/seeddesk/app-repositories/`, the store:
//!   - `<name>/`, one clone per configured repository, where chats keep
//!     their worktrees until they are archived ([`chat_worktrees`]);
//!   - `.status.json`, the [`status`] the page shows: cloning, ready, a failed
//!     clone or fetch, and what later work reports about a repository;
//!   - `.locks/`, the [`lock`] files every writer meets at;
//!   - `.holds/<name>/`, the [`holds`] that keep a removed repository's clone
//!     until nothing uses it any more;
//!   - `.installed/<name>/`, the [`installation`]: which of the repository's
//!     apps are installed into SeedDesk's [`user_layer`], and the last good
//!     build of each;
//!   - `.staging/`, clones being made and clones being retired;
//!   - `.removals/<name>.json`, what the person agreed to delete with a
//!     removed repository's clone that only this computer has
//!     ([`local_work`]).
//!
//! Which addresses SeedDesk reaches a repository at, and how its Git is held
//! to them, is [`remote`].
//!
//! A SeedDesk repository's merge manager integrates, lands and pushes the
//! work chats did in a clone; what it keeps there is named in [`landing`].
//!
//! The tools that build and test the apps never read any of this: the host
//! that runs them names the repositories it hands them in a [`host_input`].
//!
//! A repository's name is the last part of its address, made unique when it
//! is added ([`name`]), and is never a name that starts with a dot, so the
//! store's own entries can never meet a clone.
//!
//! The paths are under the home directory rather than the XDG variables
//! because the programs that meet here are started in different ways and need
//! not agree on those variables: two programs reading two files is two
//! programs with no shared configuration at all.

pub mod approvals;
pub mod assets;
pub mod capabilities;
pub mod channel_peers;
pub mod chat_worktrees;
pub mod configuration;
pub mod credentials;
#[cfg(any(test, feature = "test-support"))]
pub mod fake_layer;
pub mod holds;
pub mod host_input;
pub mod installation;
mod invisible_text;
pub mod landing;
pub mod local_work;
pub mod locations;
pub mod lock;
pub mod name;
pub mod private_files;
pub mod remote;
pub mod snapshot;
pub mod status;
pub mod theme_installation;
pub mod user_layer;

pub use approvals::{Approvals, ApprovedRepository};
pub use capabilities::{
    AppCapabilities, AppManifestSummary, AppRiskProfile, ApprovedAppCapabilities,
    CapabilityEscalation, CapabilityFact, HidDeviceCapability, NetworkCapability,
    RepositoryCapabilityDiff, RepositoryCapabilitySummary, RepositoryRiskProfile, RiskLevel,
};
pub use configuration::{Configuration, RepositoryEntry, RepositoryTrust};
pub use host_input::{HostInput, HostRepository};
pub use locations::Locations;
pub use name::RepositoryName;
pub use status::{CandidateProfile, CloneState, HistoryRewritten, RepositoryStatus, Status};

pub use seeddesk_asset_approvals::bounded_text;

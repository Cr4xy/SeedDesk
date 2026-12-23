//! Which asset repositories the person lists, how each is trusted and what
//! the person approved, as far as the broker needs it.
//!
//! An entry of the user application layer the Mutator's installer made names
//! the asset repository it came from. Removing a repository on the Asset
//! Repositories page of Settings rewrites the person's list,
//! `~/.config/seeddesk/app-repositories.json`; taking the repository's
//! entries out of the layer, forgetting what was installed from it and
//! deleting its clone is done by Settings at that press when it can, or else
//! by the Mutator whenever one is open. Until
//! then the broker withholds every entry whose repository the list no longer
//! names: the entry stays in the layer, but is laid over no desktop, so the
//! app leaves Start and its next launches and its background half is ended. Nothing about it waits for the Mutator.
//!
//! The broker also reads each listed repository's trust mode (`external` or
//! `co_dev`, with legacy Schema 1 entries treated as `co_dev`). Apps from an
//! `external` repository never strip file-type or extension claims from
//! SeedDesk's own built-in applications or `co_dev` entries.
//!
//! An external repository's apps run only within what the person approved.
//! Its entry is laid over only while what it declares is within what the
//! approvals record, `~/.config/seeddesk/app-repository-approvals.json`,
//! keeps for that app, and only when the record is of exactly the commit the
//! list names as approved. That holds for the approved commit's own build
//! and for an older build kept while that commit is being built, so an
//! update takes nothing away in the meantime; an update that narrows what
//! the app may do, an app the record does not name, or a record that cannot
//! be read withholds every external app at once, and a repository with no
//! approved commit — one added again after being removed, say — lays
//! nothing. The
//! record's format and that comparison are `seeddesk-asset-approvals`', the
//! same code the Mutator and Settings apply.
//!
//! Which theme programs the person approved is a file of its own beside the
//! record, `~/.config/seeddesk/app-repository-theme-modules.json`, read with
//! it. Missing or unreadable, it lets no external theme's program run and
//! withholds nothing else. The module record is a source check only.
//! A watched, matching decision in `theme-permissions.json` is required
//! for every extra package permission, including running the approved module.
//! SeedDesk's own effects are independent of the list and decisions.
//!
//! The broker reads the list and these records when the session starts,
//! whenever the folder they are kept in changes, and before every change to
//! the layer, so the moment Remove is pressed, a repository's trust mode is
//! toggled or a commit is approved is the moment the desktop catalog updates,
//! and adding a repository back lays over only what is approved for it.
//!
//! Only the names, trust modes and approved commits of the list matter here.
//! Its format is the one `seeddesk-asset-repositories::configuration` owns;
//! this reader is a copy of the little of it the broker needs, so the broker
//! does not take in that crate, which changes with the Mutator's workflow. A
//! missing list lists no repository, as it does for every other reader of it.
//! A list the broker cannot read, malformed or of a newer format, withholds
//! nothing, because guessing what the person meant must not take their apps
//! away, but every repository app then counts as external: it takes no file
//! claim from anything else and runs as an external app does.

use super::*;
use crate::desktop_protocol::{DesktopThemeAccess, DesktopThemeOperation, RepositoryApplication};
use seeddesk_asset_approvals::{
    approvals::{self, Approvals},
    capabilities::{
        AppCapabilities as ApprovedCapabilities, HidDeviceCapability as ApprovedHidDevice,
        NetworkCapability as ApprovedNetwork,
    },
    installed_build_may_run, is_valid_commit, theme_modules,
    theme_permissions::{self, PackageOrigin, ThemeGrants, ThemeRequest},
    ApprovedAppCapabilities, RepositoryName,
};
use seeddesk_core::renderer_protocol::{
    ThemeBundlePermissions, ThemeBundleTrustMode, ThemeRepositoryAuthority,
};
use seeddesk_ui::appearance::theme::{
    repository as theme_catalogue, ApprovedThemeModule, AssetThemeSource, ModuleDigest, Theme,
    WasmTrustContext, SHIPPED,
};
use serde::de::IgnoredAny;
use std::os::fd::{BorrowedFd, OwnedFd};

const REPOSITORY_LIST_UNDER_HOME: &str = ".config/seeddesk/app-repositories.json";
/// The folder the list is kept in, replaced whole by a rename into it.
const REPOSITORY_LIST_FOLDER_UNDER_HOME: &str = ".config/seeddesk";
/// The folder that folder is made in, watched until it exists.
const CONFIGURATION_FOLDER_UNDER_HOME: &str = ".config";
/// The legacy list format this broker still reads (all entries default to CoDev).
const LEGACY_REPOSITORY_LIST_SCHEMA: u32 = 1;
const CURRENT_REPOSITORY_LIST_SCHEMA: u32 = 2;
/// The largest list read, as its owner bounds it.
const MAX_REPOSITORY_LIST_BYTES: u64 = 256 * 1024;
/// How often the list's folder is looked for anew when it appears or goes
/// just as its watch is made. Failing that, the watch counts as failed.
const ARM_ATTEMPTS: usize = 8;
/// How long after a failed attempt to lay the layer again for a changed list
/// the broker tries once more.
pub(super) const REPOSITORY_LISTING_RETRY: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RepositoryTrust {
    External,
    CoDev,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ListedRepository {
    pub(super) trust: RepositoryTrust,
    /// The commit the person approved, for an external repository: only a
    /// full commit name counts, and a co-developed repository keeps none.
    pub(super) approved_commit: Option<String>,
}

impl ListedRepository {
    #[cfg(test)]
    pub(super) fn co_dev() -> Self {
        Self {
            trust: RepositoryTrust::CoDev,
            approved_commit: None,
        }
    }

    #[cfg(test)]
    pub(super) fn external(approved_commit: Option<&str>) -> Self {
        Self {
            trust: RepositoryTrust::External,
            approved_commit: approved_commit.map(str::to_owned),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct ListedRepositories {
    pub(super) repositories: BTreeMap<String, ListedRepository>,
    /// What the approvals record keeps, or nothing when it cannot be read,
    /// which withholds every external app.
    pub(super) approvals: Option<Approvals>,
    /// Rebuilt on a directory change, so drawing a frame never hashes files.
    pub(super) package_grants: BTreeMap<String, PackageGrant>,
    pub(super) desktop_grants: BTreeMap<String, std::sync::Arc<DesktopThemeAccess>>,
}

fn granted_permissions(
    grants: &ThemeGrants,
    request: &ThemeRequest,
) -> Option<ThemeBundlePermissions> {
    use seeddesk_asset_approvals::capabilities::ThemePermission::{
        DeformWindows, DrawOverlay, LinkControls, ReactToWindows, ReadPointer, ReadScreen,
        RunModule,
    };
    let granted = &grants.decision(request)?.0;
    let permissions = ThemeBundlePermissions {
        run_module: granted.contains(&RunModule),
        draw_overlay: granted.contains(&DrawOverlay),
        read_screen: granted.contains(&ReadScreen),
        read_pointer: granted.contains(&ReadPointer),
        // The module bends windows only with this; the desktop is told it as well.
        deform_windows: granted.contains(&DeformWindows),
        // The module is told the bar's controls and decorates chrome slots only with these;
        // the desktop is told them as well.
        link_controls: granted.contains(&LinkControls),
        react_to_windows: granted.contains(&ReactToWindows),
    };
    // Bending windows, linking controls or reacting to windows alone runs no module and gives
    // the renderer no access.
    let access = ThemeBundlePermissions {
        deform_windows: false,
        link_controls: false,
        react_to_windows: false,
        ..permissions
    };
    (access != ThemeBundlePermissions::default()).then_some(permissions)
}

/// Forward each desktop permission independently. An effect that needs
/// several operations must check all of them before using any input.
fn desktop_operations(
    grants: &ThemeGrants,
    request: &ThemeRequest,
) -> Option<Vec<DesktopThemeOperation>> {
    use seeddesk_asset_approvals::capabilities::ThemePermission as Permission;
    use DesktopThemeOperation as Operation;
    let granted = &grants.decision(request)?.0;
    let mut operations = Vec::new();
    if granted.contains(&Permission::ReactToWindows) {
        operations.push(Operation::ReactToWindows);
    }
    if granted.contains(&Permission::LinkControls) {
        operations.push(Operation::LinkControls);
    }
    if granted.contains(&Permission::DeformWindows) {
        operations.push(Operation::DeformWindows);
    }
    if granted.contains(&Permission::ReadPointer) {
        operations.push(Operation::ReadPointer);
    }
    (!operations.is_empty()).then_some(operations)
}

/// SeedDesk selects its own effects from the compiled files. Never consult
/// a catalogue, a gallery override or a permission record for this table.
/// Each consumer checks its own copy of the file before using the inputs.
pub(super) struct BuiltInEffects {
    pub(super) desktop: Option<std::sync::Arc<DesktopThemeAccess>>,
    pub(super) bundle: Option<ThemeBundleTrustMode>,
}

fn built_in_effects_for_theme(theme: &Theme, raw_file: &[u8]) -> Option<BuiltInEffects> {
    use DesktopThemeOperation::{DeformWindows, LinkControls, ReactToWindows, ReadPointer};
    let required = theme.required_built_in_permissions();
    if required.is_empty() {
        return None;
    }
    let mut operations = Vec::new();
    if required.desktop.react_to_windows {
        operations.push(ReactToWindows);
    }
    if required.desktop.link_controls {
        operations.push(LinkControls);
    }
    if required.desktop.deform_windows {
        operations.push(DeformWindows);
    }
    if required.desktop.read_pointer {
        operations.push(ReadPointer);
    }
    let identity = crate::digest::sha256(raw_file);
    let desktop = (!operations.is_empty()).then(|| {
        std::sync::Arc::new(DesktopThemeAccess {
            reference: theme.name.clone(),
            commit: None,
            preview_owner: None,
            identity,
            operations,
        })
    });
    let bundle = (!required.bundle.is_empty()).then_some(ThemeBundleTrustMode::BuiltInGranted {
        manifest_sha256: identity,
        permissions: ThemeBundlePermissions {
            read_pointer: required.bundle.read_pointer,
            read_screen: required.bundle.read_screen,
            run_module: required.bundle.run_module,
            draw_overlay: required.bundle.draw_overlay,
            deform_windows: required.bundle.deform_windows,
            link_controls: required.bundle.link_controls,
            react_to_windows: required.bundle.react_to_windows,
        },
    });
    Some(BuiltInEffects { desktop, bundle })
}

pub(super) fn built_in_effects(name: &str) -> Option<&'static BuiltInEffects> {
    static EFFECTS: std::sync::OnceLock<BTreeMap<&str, BuiltInEffects>> =
        std::sync::OnceLock::new();
    EFFECTS
        .get_or_init(|| {
            SHIPPED
                .iter()
                .filter_map(|shipped| {
                    let parsed = Theme::parse(shipped.file).unwrap_or_else(|error| {
                        panic!("shipped theme {:?} failed to parse: {error}", shipped.name)
                    });
                    let effects = built_in_effects_for_theme(&parsed, shipped.file.as_bytes())?;
                    Some((shipped.name, effects))
                })
                .collect()
        })
        .get(name)
}

/// Only the small declaration survives parsing the catalogues. The desktop
/// may choose a reference but cannot supply a declaration or preview owner.
struct Package {
    reference: String,
    commit: String,
    preview_owner: Option<String>,
    request: theme_catalogue::RequestedAccess,
    module: Option<ModuleDigest>,
}

fn read_packages(home: PathBuf) -> Vec<Package> {
    let mut catalogue = theme_catalogue::CatalogueCache::new(home);
    catalogue.refresh();
    catalogue
        .snapshot()
        .themes
        .iter()
        .filter_map(|entry| {
            Some(Package {
                request: entry.request.clone()?,
                reference: entry.reference.clone(),
                commit: entry.commit.clone()?,
                preview_owner: entry.preview_owner.clone(),
                module: entry
                    .theme
                    .bundle
                    .as_ref()
                    .and_then(|bundle| bundle.wasm.as_ref())
                    .and_then(|module| ModuleDigest::parse(&module.sha256)),
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PackageGrant {
    commit: String,
    preview: bool,
    mode: ThemeBundleTrustMode,
}

impl Package {
    fn request(&self, listed: &ListedRepositories) -> Option<ThemeRequest> {
        use seeddesk_asset_approvals::capabilities::{ThemePermission, ThemePermissions};
        let (name, id) = theme_catalogue::split_reference(&self.reference)?;
        let repository = RepositoryName::parse(name).ok()?;
        let entry = listed.repositories.get(name);
        let co_dev = entry.is_some_and(|repo| repo.trust == RepositoryTrust::CoDev);
        let origin = if let Some(owner) = &self.preview_owner {
            PackageOrigin::Preview { owner }
        } else if co_dev {
            PackageOrigin::CoDev
        } else {
            PackageOrigin::External {
                listed_commit: entry?.approved_commit.as_deref()?,
                approvals: listed.approvals.as_ref()?,
            }
        };
        let theme_catalogue::RequestedAccess {
            source_sha256,
            run_module,
            draw_overlay,
            read_screen,
            read_pointer,
            react_to_windows,
            deform_windows,
            link_controls,
        } = &self.request;
        let requested = ThemePermissions(
            [
                (*run_module, ThemePermission::RunModule),
                (*draw_overlay, ThemePermission::DrawOverlay),
                (*read_screen, ThemePermission::ReadScreen),
                (*read_pointer, ThemePermission::ReadPointer),
                (*react_to_windows, ThemePermission::ReactToWindows),
                (*deform_windows, ThemePermission::DeformWindows),
                (*link_controls, ThemePermission::LinkControls),
            ]
            .into_iter()
            .filter_map(|(asked, permission)| asked.then_some(permission))
            .collect(),
        );
        theme_permissions::package_request(
            repository,
            id,
            &self.commit,
            source_sha256,
            requested,
            origin,
        )
    }

    fn grant(
        &self,
        listed: &ListedRepositories,
        grants: &ThemeGrants,
        request: &ThemeRequest,
    ) -> Option<PackageGrant> {
        let (name, id) = theme_catalogue::split_reference(&self.reference)?;
        let co_dev = listed.trust(name) == Some(RepositoryTrust::CoDev);
        let mut permissions = granted_permissions(grants, request)?;
        let preview = self.preview_owner.is_some();
        let source = WasmTrustContext::for_asset_repository(AssetThemeSource {
            co_developed: co_dev,
            preview,
            commit: &self.commit,
            approved: listed.approved_module(name, id),
            // The legacy combined input grant is never consulted.
            approved_commit: None,
            sighted: false,
        });
        let authority = match source {
            WasmTrustContext::CoDevRepository { .. } => {
                permissions.run_module &= self.module.is_some();
                ThemeRepositoryAuthority::CoDev
            }
            WasmTrustContext::ExternalRepository {
                approved_module, ..
            } => {
                let module = approved_module.filter(|digest| Some(*digest) == self.module);
                permissions.run_module &= module.is_some();
                ThemeRepositoryAuthority::External {
                    module_sha256: module.map(|digest| digest.bytes()),
                }
            }
            WasmTrustContext::BuiltInTheme => return None,
        };
        if permissions == ThemeBundlePermissions::default() {
            return None;
        }
        Some(PackageGrant {
            commit: self.commit.clone(),
            preview,
            mode: ThemeBundleTrustMode::AssetRepoGranted {
                request_sha256: crate::digest::sha256(&serde_json::to_vec(request).ok()?),
                manifest_sha256: ModuleDigest::parse(&self.request.source_sha256)?.bytes(),
                authority,
                permissions,
            },
        })
    }
}

impl ListedRepositories {
    pub(super) fn approved_module(&self, name: &str, id: &str) -> Option<ApprovedThemeModule<'_>> {
        let entry = self.repositories.get(name)?;
        if entry.trust != RepositoryTrust::External {
            return None;
        }
        let (commit, digest) = seeddesk_asset_approvals::approved_theme_module(
            entry.approved_commit.as_deref(),
            self.approvals.as_ref()?.named(name),
            id,
        )?;
        Some(ApprovedThemeModule {
            commit,
            module: ModuleDigest::parse(digest)?,
        })
    }

    pub(super) fn package_grant(
        &self,
        hint: &crate::desktop_protocol::ActiveThemeHint,
    ) -> Option<ThemeBundleTrustMode> {
        let grant = self.package_grants.get(&hint.reference)?;
        (hint.commit.as_ref() == Some(&grant.commit) && hint.preview == grant.preview)
            .then_some(grant.mode)
    }

    fn apply_decisions(&mut self, home: &Path, packages: &[Package]) {
        let grants = match theme_permissions::read_under_home(home) {
            Ok(grants) => grants,
            Err(error) => {
                warn!(event = "theme_permissions_unreadable", %error, "no repository theme permissions apply");
                return;
            }
        };
        if grants.decisions().is_empty() {
            return;
        }
        for package in packages {
            let Some(request) = package.request(self) else {
                continue;
            };
            if let Some(grant) = package.grant(self, &grants, &request) {
                self.package_grants.insert(package.reference.clone(), grant);
            }
            if let Some(operations) = desktop_operations(&grants, &request) {
                let Ok(bytes) = serde_json::to_vec(&package.request) else {
                    continue;
                };
                self.remember_desktop_access(DesktopThemeAccess {
                    reference: package.reference.clone(),
                    commit: Some(package.commit.clone()),
                    preview_owner: package.preview_owner.clone(),
                    identity: crate::digest::sha256(&bytes),
                    operations,
                });
            }
        }
    }

    fn remember_desktop_access(&mut self, access: DesktopThemeAccess) {
        self.desktop_grants
            .insert(access.reference.clone(), std::sync::Arc::new(access));
    }

    pub(super) fn trust(&self, repository: &str) -> Option<RepositoryTrust> {
        self.repositories.get(repository).map(|listed| listed.trust)
    }

    /// Whether the entry of `application`, built from `build`, may not run:
    /// its repository is unlisted, or it is external and the entry is not
    /// within what the person approved ([`installed_build_may_run`]).
    fn withholds(
        &self,
        repository: &str,
        build: &str,
        application: &RepositoryApplication,
    ) -> bool {
        match self.repositories.get(repository) {
            None => true,
            Some(ListedRepository {
                trust: RepositoryTrust::CoDev,
                ..
            }) => false,
            Some(ListedRepository {
                trust: RepositoryTrust::External,
                approved_commit,
            }) => !installed_build_may_run(
                approved_commit.as_deref(),
                self.approvals
                    .as_ref()
                    .and_then(|approvals| approvals.named(repository)),
                &application.id,
                build,
                &approved_capabilities(application),
            ),
        }
    }
}

/// The wire forms match, but every field is mapped explicitly so adding a field on either side
/// causes a compile error instead of silently omitting it from approval checks.
fn approved_capabilities(application: &RepositoryApplication) -> ApprovedAppCapabilities {
    let declared = &application.capabilities;
    ApprovedAppCapabilities {
        background: application.background,
        noninteractive: application.noninteractive,
        capabilities: ApprovedCapabilities {
            network: match &declared.network {
                crate::desktop_protocol::NetworkCapability::None => ApprovedNetwork::None,
                crate::desktop_protocol::NetworkCapability::Domains { domains } => {
                    ApprovedNetwork::Domains {
                        domains: domains.clone(),
                    }
                }
                crate::desktop_protocol::NetworkCapability::Internet => ApprovedNetwork::Internet,
            },
            midi: declared.midi,
            recording: declared.recording,
            inspect_desktop: declared.inspect_desktop,
            control_desktop: declared.control_desktop,
            tray: declared.tray,
            hid: declared
                .hid
                .iter()
                .map(|device| ApprovedHidDevice {
                    vendor: device.vendor,
                    product: device.product,
                })
                .collect(),
            mutator_attention: declared.mutator_attention,
            keyring: declared.keyring,
            app_ipc: declared.app_ipc.clone(),
            host_access: declared.host_access,
        },
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) enum RepositoryListing {
    /// The list could not be read, so nothing is withheld, and every
    /// repository app counts as external.
    #[default]
    Unknown,
    Listed(ListedRepositories),
}

impl RepositoryListing {
    /// The list and the approvals record kept below `home`, or
    /// [`Self::Unknown`] with the reason in the journal.
    pub(super) fn read(home: &Path) -> Self {
        Self::read_with_packages(home, &[])
    }

    #[cfg(test)]
    pub(super) fn read_with_catalogue(home: &Path) -> Self {
        Self::read_with_packages(home, &read_packages(home.to_owned()))
    }

    fn read_with_packages(home: &Path, packages: &[Package]) -> Self {
        let path = home.join(REPOSITORY_LIST_UNDER_HOME);
        let repositories = match read_listed_repositories(&path) {
            Ok(repositories) => repositories,
            Err(error) => {
                warn!(
                    event = "asset_repository_list_unreadable",
                    path = %path.display(),
                    error = %format_args!("{error:#}"),
                    "no installed app is withheld until the list can be read again, and every repository app counts as external"
                );
                return Self::Unknown;
            }
        };
        let approvals = match approvals::read_under_home(home) {
            Ok(approvals) => {
                let modules = theme_modules::read_under_home(home).unwrap_or_else(|error| {
                    warn!(
                        event = "asset_repository_theme_modules_unreadable",
                        path = %home.join(theme_modules::THEME_MODULES_UNDER_HOME).display(),
                        %error,
                        "no external repository's theme runs its program until the file can be read again"
                    );
                    Default::default()
                });
                Some(approvals.with_theme_modules(&modules))
            }
            Err(error) => {
                if repositories
                    .values()
                    .any(|listed| listed.trust == RepositoryTrust::External)
                {
                    warn!(
                        event = "asset_repository_approvals_unreadable",
                        path = %home.join(approvals::APPROVALS_UNDER_HOME).display(),
                        %error,
                        "no external repository's app runs until the record can be read again"
                    );
                }
                None
            }
        };
        let mut listed = ListedRepositories {
            repositories,
            approvals,
            ..Default::default()
        };
        listed.apply_decisions(home, packages);
        Self::Listed(listed)
    }

    pub(super) fn unlists(&self, repository: &str) -> bool {
        match self {
            Self::Unknown => false,
            Self::Listed(listed) => !listed.repositories.contains_key(repository),
        }
    }

    /// Whether `entry` is withheld: it came from an asset repository the list
    /// no longer names, or from an external one and is not within what the
    /// person approved. An entry installed from no repository never is.
    pub(super) fn withholds(&self, entry: &UserApplicationEntry) -> bool {
        let Some(repository) = entry.application.repository.as_deref() else {
            return false;
        };
        match self {
            Self::Unknown => false,
            Self::Listed(listed) => {
                listed.withholds(repository, &entry.build_id, &entry.application)
            }
        }
    }

    pub(super) fn is_external_repository(&self, repository: &str) -> bool {
        match self {
            Self::Unknown => true,
            Self::Listed(listed) => listed.trust(repository) == Some(RepositoryTrust::External),
        }
    }

    pub(super) fn is_external(&self, application: &RepositoryApplication) -> bool {
        application
            .repository
            .as_deref()
            .is_some_and(|repository| self.is_external_repository(repository))
    }
}

/// The entries of `entries` that `listing` lets be laid over a desktop,
/// borrowed whole in the ordinary case of none withheld.
pub(super) fn listed_user_applications<'a>(
    entries: &'a BTreeMap<String, UserApplicationEntry>,
    listing: &RepositoryListing,
) -> Cow<'a, BTreeMap<String, UserApplicationEntry>> {
    if !entries.values().any(|entry| listing.withholds(entry)) {
        return Cow::Borrowed(entries);
    }
    Cow::Owned(
        entries
            .iter()
            .filter(|(_, entry)| !listing.withholds(entry))
            .map(|(identifier, entry)| (identifier.clone(), entry.clone()))
            .collect(),
    )
}

pub(super) fn withheld_user_applications(
    entries: &BTreeMap<String, UserApplicationEntry>,
    listing: &RepositoryListing,
) -> BTreeSet<String> {
    entries
        .iter()
        .filter(|(_, entry)| listing.withholds(entry))
        .map(|(identifier, _)| identifier.clone())
        .collect()
}

pub(super) fn external_user_applications(
    entries: &BTreeMap<String, UserApplicationEntry>,
    listing: &RepositoryListing,
) -> BTreeSet<String> {
    entries
        .iter()
        .filter(|(_, entry)| listing.is_external(&entry.application))
        .map(|(identifier, _)| identifier.clone())
        .collect()
}

/// The repositories, trust modes and approved commits the list at `path`
/// holds; none when there is no list.
fn read_listed_repositories(path: &Path) -> Result<BTreeMap<String, ListedRepository>> {
    #[derive(Deserialize)]
    struct Schema {
        schema: u32,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DocumentV1 {
        #[allow(dead_code)]
        schema: u32,
        repositories: Vec<EntryV1>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EntryV1 {
        name: String,
        #[allow(dead_code)]
        url: IgnoredAny,
        #[allow(dead_code)]
        #[serde(default)]
        branch: Option<IgnoredAny>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DocumentV2 {
        #[allow(dead_code)]
        schema: u32,
        repositories: Vec<EntryV2>,
    }
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct EntryV2 {
        name: String,
        #[allow(dead_code)]
        url: IgnoredAny,
        #[allow(dead_code)]
        #[serde(default)]
        branch: Option<IgnoredAny>,
        trust: RepositoryTrust,
        /// Read as any value, so a malformed one approves nothing rather
        /// than making the whole list unreadable, which withholds nothing.
        #[serde(default)]
        approved_commit: Option<serde_json::Value>,
    }

    let file = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
    {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error).with_context(|| format!("open {}", path.display())),
    };
    ensure!(file.metadata()?.is_file(), "it is not a regular file");
    let mut encoded = Vec::new();
    file.take(MAX_REPOSITORY_LIST_BYTES + 1)
        .read_to_end(&mut encoded)
        .with_context(|| format!("read {}", path.display()))?;
    ensure!(
        encoded.len() as u64 <= MAX_REPOSITORY_LIST_BYTES,
        "it is larger than {MAX_REPOSITORY_LIST_BYTES} bytes"
    );
    let schema = serde_json::from_slice::<Schema>(&encoded)?.schema;
    let mut entries = BTreeMap::new();
    match schema {
        LEGACY_REPOSITORY_LIST_SCHEMA => {
            let document = serde_json::from_slice::<DocumentV1>(&encoded)?;
            for entry in document.repositories {
                ensure!(
                    entries
                        .insert(
                            entry.name.clone(),
                            ListedRepository {
                                trust: RepositoryTrust::CoDev,
                                approved_commit: None,
                            }
                        )
                        .is_none(),
                    "it names two repositories {:?}",
                    entry.name
                );
            }
        }
        CURRENT_REPOSITORY_LIST_SCHEMA => {
            let document = serde_json::from_slice::<DocumentV2>(&encoded)?;
            for entry in document.repositories {
                // Only an external repository keeps an approved commit, and
                // only its full name counts: anything else approves nothing.
                let approved_commit = entry
                    .approved_commit
                    .as_ref()
                    .and_then(serde_json::Value::as_str)
                    .filter(|commit| {
                        entry.trust == RepositoryTrust::External && is_valid_commit(commit)
                    })
                    .map(str::to_owned);
                ensure!(
                    entries
                        .insert(
                            entry.name.clone(),
                            ListedRepository {
                                trust: entry.trust,
                                approved_commit,
                            }
                        )
                        .is_none(),
                    "it names two repositories {:?}",
                    entry.name
                );
            }
        }
        _ => bail!(
            "it is format {schema}, and this SeedDesk reads formats {LEGACY_REPOSITORY_LIST_SCHEMA} and {CURRENT_REPOSITORY_LIST_SCHEMA}"
        ),
    }
    Ok(entries)
}

/// Watches only the list's folder (not ancestors, to avoid waking the session loop on unrelated
/// home writes). Falls back to its parent or home until the folder exists, then moves the watch
/// onto it.
pub(super) struct RepositoryListWatch {
    home: PathBuf,
    changes: seeddesk_wait::Changes,
    watched: Option<(PathBuf, i32)>,
}

impl RepositoryListWatch {
    /// Watches the list kept below `home`. Made before the list is first
    /// read, so no change made in between is missed.
    pub(super) fn new(home: &Path) -> io::Result<Self> {
        let mut watch = Self {
            home: home.to_owned(),
            changes: seeddesk_wait::Changes::new()?,
            watched: None,
        };
        watch.arm();
        Ok(watch)
    }

    #[cfg(test)]
    pub(super) fn unarmed(home: &Path) -> Self {
        let mut watch = Self::new(home).expect("a watch");
        if let Some((_, key)) = watch.watched.take() {
            watch.changes.unwatch(key).expect("watched");
        }
        watch
    }

    fn arm(&mut self) {
        let home = self.home.clone();
        self.arm_at(|| {
            [
                REPOSITORY_LIST_FOLDER_UNDER_HOME,
                CONFIGURATION_FOLDER_UNDER_HOME,
            ]
            .into_iter()
            .map(|folder| home.join(folder))
            .chain(std::iter::once(home.clone()))
            .find(|folder| folder.is_dir())
        });
    }

    /// Watches the folder `nearest` answers. A folder made, or gone, between
    /// that answer and the watch would be missed, so the watch counts only
    /// once `nearest` answers the same after it as before it.
    fn arm_at(&mut self, mut nearest: impl FnMut() -> Option<PathBuf>) {
        let before = self.watched.take();
        let mut wanted = nearest();
        let mut settled = false;
        for _ in 0..ARM_ATTEMPTS {
            // Watching a folder again answers its existing key, or a new one
            // when it was replaced; either way only the current one is kept.
            let armed = wanted.as_ref().map(|folder| {
                self.changes
                    .watch_key(folder)
                    .map(|key| (folder.clone(), key))
            });
            let after = nearest();
            if after == wanted {
                settled = true;
                match armed {
                    Some(Ok(armed)) => self.watched = Some(armed),
                    Some(Err(error)) => warn!(
                        event = "asset_repository_list_unwatched",
                        folder = ?wanted,
                        %error,
                        "a change to the list is noticed at the next change to the user applications instead"
                    ),
                    None => {}
                }
                break;
            }
            let kept = before.as_ref().map(|(_, key)| *key);
            if let Some(Ok((_, key))) =
                armed.filter(|armed| armed.as_ref().is_ok_and(|(_, key)| Some(*key) != kept))
            {
                let _ = self.changes.unwatch(key);
            }
            wanted = after;
        }
        if !settled {
            warn!(
                event = "asset_repository_list_unwatched",
                attempts = ARM_ATTEMPTS,
                "the list's folder kept appearing and going while it was looked for; a change to the list is noticed at the next change to the user applications instead"
            );
        }
        if let Some((_, previous)) = before {
            if self
                .watched
                .as_ref()
                .is_none_or(|(_, key)| *key != previous)
            {
                let _ = self.changes.unwatch(previous);
            }
        }
    }

    fn armed(&self) -> bool {
        self.watched.is_some()
    }

    pub(super) fn take(&mut self) -> bool {
        let changed = match self.changes.take() {
            Ok(changes) => !changes.is_empty(),
            Err(error) => {
                warn!(
                    event = "asset_repository_list_unwatched",
                    %error,
                    "the list is read again"
                );
                true
            }
        };
        if changed {
            self.arm();
        }
        changed
    }
}

impl AsFd for RepositoryListWatch {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.changes.as_fd()
    }
}

/// The catalogues are too large to parse on the thread that draws.
/// Subscribe before reading. A change retires the old declarations at
/// once, even when a previous read has yet to finish.
#[derive(Default)]
struct PackageWatch {
    paths: Option<(seeddesk_wait::Paths, RegistrationToken)>,
    reader: Option<(seeddesk_wait::Thread<Vec<Package>>, RegistrationToken)>,
    ready: bool,
    rescan: bool,
    current: Vec<Package>,
}

impl PackageWatch {
    fn subscribe(
        handle: &LoopHandle<'static, Runtime>,
        source: &impl AsFd,
    ) -> Result<RegistrationToken> {
        let readiness = source.as_fd().try_clone_to_owned()?;
        handle
            .insert_source(
                Generic::new(readiness, Interest::READ, Mode::Level),
                |_, _, runtime| {
                    runtime.repository_listing.packages.ready = true;
                    Ok(PostAction::Continue)
                },
            )
            .map_err(|error| anyhow!("{error}"))
    }

    fn arm(&mut self, handle: &LoopHandle<'static, Runtime>, home: &Path) -> Result<()> {
        let paths = seeddesk_wait::Paths::new([
            theme_catalogue::catalogue_path(home),
            theme_catalogue::preview_path(home),
            theme_catalogue::repository_list_path(home),
        ])?;
        let token = Self::subscribe(handle, &paths)?;
        self.paths = Some((paths, token));
        self.rescan = true;
        Ok(())
    }

    fn start_read(&mut self, handle: &LoopHandle<'static, Runtime>, home: &Path) -> Result<()> {
        if !theme_catalogue::catalogue_path(home).exists()
            && !theme_catalogue::preview_path(home).exists()
        {
            return Ok(());
        }
        let home = home.to_owned();
        let reader = seeddesk_wait::spawn(
            std::thread::Builder::new().name("theme-requests".into()),
            move || read_packages(home),
        )?;
        let token = Self::subscribe(handle, &reader)?;
        self.reader = Some((reader, token));
        Ok(())
    }

    /// A completion and an invalidation may arrive in either order. Drain
    /// changes after collecting the result, before letting any grant use it.
    fn refresh(&mut self, handle: &LoopHandle<'static, Runtime>, home: &Path) -> bool {
        self.ready = false;
        let mut completed = None;
        if self
            .reader
            .as_ref()
            .is_some_and(|(reader, _)| reader.is_finished())
        {
            let (reader, token) = self.reader.take().expect("finished reader");
            handle.remove(token);
            completed = Some(reader.join().unwrap_or_default());
        }
        if self.paths.is_none() {
            if let Err(error) = self.arm(handle, home) {
                warn!(event = "theme_catalogue_unwatched", %error, "no package permissions apply");
                return false;
            }
        }
        let (paths, token) = self.paths.as_mut().expect("armed above");
        // Changes::take is bounded. A later batch may already contain
        // a withdrawal, so defer the scan and drop any pending result.
        let changes = paths.take().and_then(|changed| {
            seeddesk_wait::ready(
                &*paths,
                seeddesk_wait::Interest::Readable,
                &seeddesk_wait::Now,
            )
            .map(|pending| (changed, pending))
        });
        match changes {
            Ok((_, true)) => {
                self.current.clear();
                self.rescan = true;
                return true;
            }
            Ok((changed, false)) => self.rescan |= changed,
            Err(error) => {
                warn!(event = "theme_catalogue_unwatched", %error, "no package permissions apply");
                handle.remove(*token);
                self.paths = None;
                self.current.clear();
                return true;
            }
        }
        if self.rescan {
            self.current.clear();
            if self.reader.is_none() {
                self.rescan = false;
                if let Err(error) = self.start_read(handle, home) {
                    warn!(event = "theme_catalogue_read_failed", %error, "no package permissions apply");
                }
            }
            return true;
        }
        if let Some(packages) = completed {
            self.current = packages;
            return true;
        }
        false
    }
}

#[derive(Default)]
pub(super) struct RepositoryListingState {
    packages: PackageWatch,
    pub(super) watch: Option<RepositoryListWatch>,
    /// The session's loop wakes for that watch.
    woken: bool,
    /// The list changed what is withheld, and the layer is still laid as the
    /// earlier list had it.
    pub(super) pending: bool,
    pub(super) retry_at: Option<Instant>,
}

impl RepositoryListingState {
    #[cfg(test)]
    pub(super) fn theme_scan_pending(&self) -> bool {
        self.packages.reader.is_some()
    }

    /// Whether a change to the list or the approvals record is noticed as it
    /// happens: its folder is watched and the loop wakes for the watch. While it is not, the person's approval of an external theme's
    /// module does not count: its withdrawal might go unseen.
    pub(super) fn watched(&self) -> bool {
        self.woken && self.watch.as_ref().is_some_and(RepositoryListWatch::armed)
    }

    /// Makes good whatever of the watch failed before, ahead of reading the
    /// list below `home`: what was read before counts for nothing the watch
    /// would have to notice.
    fn rearm(&mut self, handle: &LoopHandle<'static, Runtime>, home: &Path) {
        match &mut self.watch {
            Some(watch) if watch.armed() => {}
            Some(watch) => watch.arm(),
            None => {
                self.watch = Self::watching(home).watch;
                self.woken = false;
            }
        }
        if !self.woken {
            insert_repository_listing_source(handle, self);
        }
    }

    pub(super) fn watching(home: &Path) -> Self {
        let watch = RepositoryListWatch::new(home)
            .map_err(|error| {
                warn!(
                    event = "asset_repository_list_unwatched",
                    %error,
                    "a change to the list is noticed at the next change to the user applications instead"
                );
            })
            .ok();
        Self {
            watch,
            ..Self::default()
        }
    }
}

/// Registers the list watch on the session loop so changes trigger maintain_repository_listing. If
/// registration fails, the session still starts and checks the list on the next user-application
/// change.
pub(super) fn insert_repository_listing_source(
    handle: &LoopHandle<'static, Runtime>,
    state: &mut RepositoryListingState,
) {
    if let Some(watch) = &state.watch {
        state.packages.refresh(handle, &watch.home);
        let readiness = watch.as_fd().try_clone_to_owned();
        wake_for(handle, state, readiness);
    }
}

pub(super) fn wake_for(
    handle: &LoopHandle<'static, Runtime>,
    state: &mut RepositoryListingState,
    readiness: io::Result<OwnedFd>,
) {
    let inserted = readiness
        .map_err(anyhow::Error::from)
        .and_then(|readiness| {
            handle
                .insert_source(
                    Generic::new(readiness, Interest::READ, Mode::Level),
                    |_, _, _| Ok(PostAction::Continue),
                )
                .map_err(|error| anyhow!("{error}"))
        });
    state.woken = inserted.is_ok();
    if let Err(error) = inserted {
        warn!(
            event = "asset_repository_list_unwatched",
            error = %format_args!("{error:#}"),
            "a change to the list is noticed at the next change to the user applications instead"
        );
    }
}

impl Runtime {
    /// A changed observation is sent even to an otherwise idle desktop.
    /// Reconciliation reads the latest decision when the request leaves. Runs every turn, and before
    /// each request, so none leaves with access the broker would refuse its answer for.
    pub(super) fn forward_theme_access_change(&mut self) {
        let access = self.active_desktop_theme_access();
        if access == self.wayland.desktop_theme_access.as_ref() {
            return;
        }
        self.wayland.desktop_theme_access = access.cloned();
        self.wayland.redraw_requested.everything();
        if self.desktop_restored && self.wayland.desktop_error.is_none() {
            self.queue_desktop_work(DesktopWork::Reconcile);
        }
    }

    pub(super) fn active_desktop_theme_access(
        &self,
    ) -> Option<&std::sync::Arc<DesktopThemeAccess>> {
        let hint = self
            .wayland
            .desktop_appearance
            .gpu_scene
            .theme_hint
            .as_ref()?;
        if self.effects_disabled || hint.high_contrast || hint.reduce_motion {
            return None;
        }
        if hint.commit.is_none() && !hint.preview {
            return built_in_effects(&hint.reference).and_then(|effects| effects.desktop.as_ref());
        }
        if !self.repository_listing.watched() {
            return None;
        }
        let RepositoryListing::Listed(listed) = &self.user_applications.listing else {
            return None;
        };
        let access = listed.desktop_grants.get(&hint.reference)?;
        (access.commit == hint.commit && access.preview_owner.is_some() == hint.preview)
            .then_some(access)
    }

    pub(super) fn repository_listing_deadline(&self) -> Option<Instant> {
        self.repository_listing
            .pending
            .then_some(self.repository_listing.retry_at)
            .flatten()
    }

    pub(super) fn maintain_repository_listing(&mut self) {
        let watched = self.repository_listing.watched();
        let config_changed = self
            .repository_listing
            .watch
            .as_mut()
            .is_some_and(RepositoryListWatch::take);
        if config_changed || self.repository_listing.packages.ready {
            self.adopt_repository_listing_since(watched, config_changed);
        }
        if self.repository_listing.pending {
            self.lay_listed_user_applications();
        }
        self.stop_withheld_background_halves();
    }

    /// Re-reads the list and re-lays the desktop layer if withheld or External entries changed. If
    /// the active theme's repository changed, redraws every display (including idle ones) so
    /// withdrawn theme modules leave all displays.
    pub(super) fn adopt_repository_listing(&mut self) {
        self.adopt_repository_listing_since(self.repository_listing.watched(), true);
    }

    fn adopt_repository_listing_since(&mut self, watched: bool, read_config: bool) {
        let before_theme = self.active_theme_listing(watched).into_owned();
        // Ahead of the read, so a watch that failed counts again only from a
        // list read since.
        if !self.repository_listing.watched() {
            self.repository_listing
                .rearm(&self.loop_handle, &self.application_session.home);
        }
        let home = &self.application_session.home;
        let packages = &mut self.repository_listing.packages;
        if packages.refresh(&self.loop_handle, home) {
            // The catalogue subscription also sees replacement of an
            // ancestor of the configuration folder. Follow the new folder
            // before reading decisions from it.
            if let Some(watch) = &mut self.repository_listing.watch {
                watch.arm();
            }
        } else if !read_config && watched {
            return;
        }
        let listing = RepositoryListing::read_with_packages(home, &packages.current);
        let previous = std::mem::replace(&mut self.user_applications.listing, listing);
        if self.active_theme_listing(self.repository_listing.watched()) != before_theme {
            self.wayland.redraw_requested.everything();
        }
        let listing = &self.user_applications.listing;
        if *listing == previous {
            return;
        }
        let entries = &self.user_applications.entries;
        let before = withheld_user_applications(entries, &previous);
        let after = withheld_user_applications(entries, listing);
        let before_external = external_user_applications(entries, &previous);
        let after_external = external_user_applications(entries, listing);
        info!(
            event = "asset_repository_list_changed",
            withheld = after.len(),
            previously_withheld = before.len(),
            external = after_external.len(),
            previously_external = before_external.len(),
            "apps from repositories no longer listed, and external apps not within what the person approved, are left out of the desktop, and trust-mode changes update file claims"
        );
        if before != after || before_external != after_external {
            self.repository_listing.pending = true;
            self.repository_listing.retry_at = None;
        }
    }

    /// Lays the layer over the desktop again as the list now has it, once
    /// nothing else is changing the registry. A full activation lays it with
    /// the current list anyway, and leaves nothing to do here.
    fn lay_listed_user_applications(&mut self) {
        if self
            .repository_listing
            .retry_at
            .is_some_and(|retry_at| crate::clock::behaviour() < retry_at)
        {
            return;
        }
        // Already laid as the list has it, by an activation since: nothing
        // withheld is laid, everything listed that no preview hides is, and
        // each laid entry's External trust mode matches the current list.
        let listed = listed_user_applications(
            &self.user_applications.entries,
            &self.user_applications.listing,
        );
        let laid = &self.application_registry.user_layer.laid;
        let expected_external = listed
            .iter()
            .filter(|(identifier, entry)| {
                !self
                    .repository_preview_suppression
                    .contains_key(*identifier)
                    && self
                        .user_applications
                        .listing
                        .is_external(&entry.application)
            })
            .map(|(identifier, _)| identifier.as_str())
            .collect::<BTreeSet<_>>();
        let laid_external = self
            .application_registry
            .user_layer
            .external
            .iter()
            .map(String::as_str)
            .collect::<BTreeSet<_>>();
        if laid
            .iter()
            .all(|identifier| listed.contains_key(identifier))
            && listed
                .keys()
                .filter(|identifier| {
                    !self
                        .repository_preview_suppression
                        .contains_key(*identifier)
                })
                .all(|identifier| laid.contains(identifier))
            && laid_external == expected_external
        {
            self.repository_listing.pending = false;
            return;
        }
        if self.reload_pending.is_some()
            || self.reload_preparing.is_some()
            || self.application_registry_preparing.is_some()
            || self.application_registry_prepared.is_some()
            || !self.registry_images_ready_for_change()
            || !self.desktop_ready_for_handover()
        {
            return;
        }
        let laid = self
            .with_registry_image_transaction(Runtime::lay_user_applications_again)
            .and_then(|laid| laid);
        match laid {
            Ok(()) => {
                self.repository_listing.pending = false;
                self.repository_listing.retry_at = None;
                info!(
                    event = "user_applications_laid_for_listing",
                    laid = self.application_registry.user_layer.laid.len(),
                    "apps from repositories no longer listed, and external apps not within what the person approved, are gone from Start and from future launches; running windows keep their processes"
                );
            }
            Err(error) => {
                self.repository_listing.retry_at =
                    Some(crate::clock::behaviour() + REPOSITORY_LISTING_RETRY);
                warn!(
                    event = "user_applications_laid_for_listing_failed",
                    error = %format_args!("{error:#}"),
                    retry_seconds = REPOSITORY_LISTING_RETRY.as_secs(),
                    "the desktop keeps offering what it offered until the layer can be laid again"
                );
            }
        }
    }

    /// Kills the whole process group of each withheld app's background half without asking it to
    /// exit, because revoked code is not asked for consent. Its exit is reaped and reported
    /// normally, except it is no crash and restarts nothing.
    pub(super) fn stop_withheld_background_halves(&mut self) {
        if !matches!(self.user_applications.listing, RepositoryListing::Listed(_)) {
            return;
        }
        for (application_id, history) in &mut self.background_halves {
            if !history.running || history.stopping {
                continue;
            }
            let Some(repository) = &history.repository else {
                continue;
            };
            let listing = &self.user_applications.listing;
            let withheld = match self.user_applications.entries.get(application_id) {
                Some(entry) if entry.application.repository.as_ref() == Some(repository) => {
                    listing.withholds(entry)
                }
                // Uninstalled since, or replaced by an entry of another
                // repository: only its own repository's listing counts.
                _ => listing.unlists(repository),
            };
            if !withheld {
                continue;
            }
            // A half still being started has no process to end yet; the turn
            // after it is adopted ends it.
            let Some(half) = self.application_children.iter().find(|child| {
                child.half == ApplicationHalf::Background && child.application_id == *application_id
            }) else {
                continue;
            };
            kill_child_process_group(half.child.id());
            history.stopping = true;
            info!(
                event = "background_half_withheld",
                %application_id,
                %repository,
                pid = half.child.id(),
                "its repository is no longer listed, or the person did not approve what it asks for, so its background half is ended and not started again"
            );
        }
    }
}

#[cfg(test)]
pub(super) fn test_theme_package(commit: &str) -> theme_catalogue::RepositoryTheme {
    use seeddesk_ui::appearance::theme::{
        named, BundleWasmModule, ThemeBundleSpec, WasmOriginPolicy, BUNDLE_SCHEMA,
    };
    let mut theme = named("original").unwrap();
    theme.name = "neon".into();
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![],
        materials: vec![],
        wasm: Some(BundleWasmModule {
            path: "lights.wasm".into(),
            sha256: "ab".repeat(32),
            max_fuel_per_frame: 500_000,
            max_memory_bytes: 1_048_576,
            origin: WasmOriginPolicy::PrecompiledWithApproval {
                artifact_sha256: "ab".repeat(32),
                source_url: "https://example.invalid/lights.wasm".into(),
            },
            uses_pointer: false,
            deforms_windows: false,
            chrome_slots: Vec::new(),
            links_controls: false,
            allowed_layers: vec![seeddesk_ui::appearance::theme::WasmDecorationLayer::Background],
        }),
        accent: None,
        background_image: None,
        fonts: seeddesk_ui::appearance::theme::BundleFonts::default(),
    });
    theme_catalogue::RepositoryTheme {
        repository: "demo".into(),
        id: "neon".into(),
        commit: commit.into(),
        request: Some(theme_catalogue::RequestedAccess {
            source_sha256: crate::digest::hex(crate::digest::sha256(
                &serde_json::to_vec(&theme).unwrap(),
            )),
            run_module: true,
            draw_overlay: false,
            read_screen: false,
            read_pointer: true,
            react_to_windows: false,
            deform_windows: false,
            link_controls: false,
        }),
        theme,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use seeddesk_asset_approvals::{
        approvals::render, ApprovedRepository, RepositoryName, RiskLevel,
    };

    const APPROVED: &str = "0123456789abcdef0123456789abcdef01234567";
    const OLDER: &str = "89abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn built_in_effects_cover_the_inputs_of_every_shipped_desktop_recipe() {
        use DesktopThemeOperation::{DeformWindows, LinkControls, ReactToWindows, ReadPointer};
        for shipped in SHIPPED {
            let recipe = seeddesk_ui::appearance::theme::Theme::parse(shipped.file).unwrap();
            let effects = built_in_effects(shipped.name);
            let operations = effects
                .and_then(|effect| effect.desktop.as_deref())
                .map_or(&[][..], |desktop| desktop.operations.as_slice());
            let responds = recipe.required_bundle_permissions().react_to_windows;
            let bends = recipe
                .bundle
                .as_ref()
                .and_then(|bundle| bundle.wasm.as_ref())
                .is_some_and(|module| module.deforms_windows);
            let pointer = effects
                .and_then(|effect| effect.bundle)
                .is_some_and(|mode| mode.permissions().read_pointer);
            for (operation, needed) in [
                (ReactToWindows, responds),
                (
                    LinkControls,
                    recipe.required_bundle_permissions().link_controls,
                ),
                (DeformWindows, bends),
                (ReadPointer, pointer),
            ] {
                assert_eq!(
                    operations.contains(&operation),
                    needed,
                    "{} {operation:?}",
                    shipped.name
                );
            }
        }
    }

    #[test]
    fn built_in_effects_are_invariant_under_theme_renaming() {
        for (index, shipped) in SHIPPED.iter().enumerate() {
            let recipe = Theme::parse(shipped.file).unwrap();
            let mut renamed = recipe.clone();
            renamed.name = format!("renamed-shipped-{index}");
            assert_eq!(
                renamed.required_built_in_permissions(),
                recipe.required_built_in_permissions(),
                "{}",
                shipped.name
            );
            let original = built_in_effects(shipped.name);
            let derived = built_in_effects_for_theme(&renamed, shipped.file.as_bytes());
            assert_eq!(
                derived
                    .as_ref()
                    .and_then(|e| e.desktop.as_deref())
                    .map(|d| d.operations.as_slice()),
                original
                    .and_then(|e| e.desktop.as_deref())
                    .map(|d| d.operations.as_slice()),
                "{}: desktop operations must be theme-name invariant",
                shipped.name
            );
            assert_eq!(
                derived.as_ref().and_then(|e| e.bundle),
                original.and_then(|e| e.bundle),
                "{}: bundle permissions must be theme-name invariant",
                shipped.name
            );
        }
    }

    #[test]
    fn built_in_effects_match_pinned_permissions_across_buckets() {
        use DesktopThemeOperation::{DeformWindows, LinkControls, ReactToWindows, ReadPointer};

        let module = ThemeBundlePermissions {
            run_module: true,
            ..Default::default()
        };
        let title_module = ThemeBundlePermissions {
            react_to_windows: true,
            ..module
        };
        let linking_module = ThemeBundlePermissions {
            link_controls: true,
            ..module
        };
        let pointer_module = ThemeBundlePermissions {
            read_pointer: true,
            ..module
        };
        let bending_module = ThemeBundlePermissions {
            deform_windows: true,
            ..pointer_module
        };
        let overlay_bending_module = ThemeBundlePermissions {
            draw_overlay: true,
            ..bending_module
        };
        let expected: &[(
            &str,
            &[DesktopThemeOperation],
            Option<ThemeBundlePermissions>,
        )] = &[
            // No privileged desktop or bundle permissions.
            ("original", &[], None),
            ("afterglow", &[], None),
            // Packaged world modules that decorate title bars' spare room.
            ("zoetrope", &[ReactToWindows], Some(title_module)),
            // Packaged world modules that decorate the panel bar's spare room, told of its
            // controls switching.
            ("escapement", &[LinkControls], Some(linking_module)),
            // Packaged world modules that draw the background only.
            ("letterpress", &[], Some(module)),
            ("murmuration", &[], Some(module)),
            ("night-freight", &[], Some(module)),
            ("orangery", &[], Some(module)),
            ("archipelago", &[], Some(module)),
            ("lodestone", &[], Some(module)),
            ("spectrum", &[], Some(module)),
            ("tidepool", &[], Some(module)),
            // The same, following the pointer.
            ("soundboard", &[ReadPointer], Some(pointer_module)),
            ("hourglass", &[ReadPointer], Some(pointer_module)),
            ("lantern-theatre", &[ReadPointer], Some(pointer_module)),
            ("cyanotype", &[ReadPointer], Some(pointer_module)),
            // Packaged world modules that bend windows, following the hand that drags them.
            (
                "sailcloth",
                &[DeformWindows, ReadPointer],
                Some(bending_module),
            ),
            (
                "concertina",
                &[DeformWindows, ReadPointer],
                Some(bending_module),
            ),
            (
                "conversation-pit",
                &[DeformWindows, ReadPointer],
                Some(bending_module),
            ),
            (
                "kohaku",
                &[DeformWindows, ReadPointer],
                Some(bending_module),
            ),
            ("paper", &[DeformWindows, ReadPointer], Some(bending_module)),
            // The same, beside pointer-reactive materials and overlay screen posts, or a module
            // that also draws ornaments in front of the desktop.
            (
                "sci-fi",
                &[DeformWindows, ReadPointer],
                Some(overlay_bending_module),
            ),
            (
                "kintsugi",
                &[DeformWindows, ReadPointer],
                Some(overlay_bending_module),
            ),
            (
                "vitrail",
                &[DeformWindows, ReadPointer],
                Some(overlay_bending_module),
            ),
        ];

        for &(name, expected_desktop, expected_bundle) in expected {
            let effects = built_in_effects(name);
            if expected_desktop.is_empty() && expected_bundle.is_none() {
                assert!(effects.is_none(), "{name} should need no built-in effects");
                continue;
            }
            let effects = effects.unwrap_or_else(|| panic!("{name} must produce built-in effects"));
            let actual_desktop = effects
                .desktop
                .as_deref()
                .map_or(&[][..], |desktop| desktop.operations.as_slice());
            assert_eq!(actual_desktop, expected_desktop, "{name} desktop ops");
            let actual_bundle = effects.bundle.map(|mode| {
                let ThemeBundleTrustMode::BuiltInGranted {
                    manifest_sha256,
                    permissions,
                } = mode
                else {
                    panic!("{name} must grant BuiltInGranted");
                };
                let shipped = SHIPPED
                    .iter()
                    .find(|s| s.name == name)
                    .expect("shipped manifest");
                assert_eq!(
                    manifest_sha256,
                    crate::digest::sha256(shipped.file.as_bytes())
                );
                permissions
            });
            assert_eq!(actual_bundle, expected_bundle, "{name} bundle permissions");
        }
    }

    #[test]
    fn desktop_permissions_do_not_enable_a_renderer_bundle() {
        use seeddesk_asset_approvals::{
            capabilities::{
                ThemePermission::{DeformWindows, LinkControls, ReactToWindows, ReadPointer},
                ThemePermissions,
            },
            theme_permissions::{ThemeDecision, ThemeSource},
        };
        let request = ThemeRequest {
            source: ThemeSource::CoDev {
                repository: RepositoryName::parse("demo").unwrap(),
                commit: "1".repeat(40),
                sha256: "a".repeat(64),
            },
            id: "sample".into(),
            permissions: ThemePermissions(
                [ReactToWindows, DeformWindows, LinkControls, ReadPointer].into(),
            ),
        };
        let mut grants = ThemeGrants::default();
        grants
            .replace(ThemeDecision {
                request: request.clone(),
                granted: ThemePermissions([ReactToWindows, DeformWindows, LinkControls].into()),
            })
            .unwrap();
        assert_eq!(granted_permissions(&grants, &request), None);
        use DesktopThemeOperation as Operation;
        assert_eq!(
            desktop_operations(&grants, &request),
            Some(vec![
                Operation::ReactToWindows,
                Operation::LinkControls,
                Operation::DeformWindows
            ])
        );
        grants
            .replace(ThemeDecision {
                request: request.clone(),
                granted: ThemePermissions([ReadPointer].into()),
            })
            .unwrap();
        assert_eq!(
            desktop_operations(&grants, &request),
            Some(vec![Operation::ReadPointer])
        );
        grants
            .replace(ThemeDecision {
                request: request.clone(),
                granted: request.permissions.clone(),
            })
            .unwrap();
        assert!(desktop_operations(&grants, &request)
            .unwrap()
            .contains(&Operation::ReadPointer));
        // Bending windows, linking controls and reacting to windows reach the renderer with the
        // input they are granted beside: the module decorates chrome slots only with them.
        assert_eq!(
            granted_permissions(&grants, &request),
            Some(ThemeBundlePermissions {
                read_pointer: true,
                deform_windows: true,
                link_controls: true,
                react_to_windows: true,
                ..Default::default()
            })
        );
    }

    fn written(
        contents: &str,
    ) -> (
        tempfile::TempDir,
        Result<BTreeMap<String, ListedRepository>>,
        RepositoryListing,
    ) {
        let home = tempfile::tempdir().expect("a home");
        let path = home.path().join(REPOSITORY_LIST_UNDER_HOME);
        fs::create_dir_all(path.parent().expect("the list's folder")).expect("the list's folder");
        seeddesk_atomic_file::write(&path, contents).expect("write the list");
        let parsed = read_listed_repositories(&path);
        let listing = RepositoryListing::read(home.path());
        (home, parsed, listing)
    }

    fn entries(items: &[(&str, ListedRepository)]) -> BTreeMap<String, ListedRepository> {
        items
            .iter()
            .map(|(name, listed)| ((*name).to_owned(), listed.clone()))
            .collect()
    }

    fn listed(
        items: &[(&str, ListedRepository)],
        approvals: Option<Approvals>,
    ) -> RepositoryListing {
        RepositoryListing::Listed(ListedRepositories {
            repositories: entries(items),
            approvals,
            package_grants: Default::default(),
            desktop_grants: Default::default(),
        })
    }

    fn names(names: &[&str]) -> BTreeSet<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn sample_entry(id: &str, repository: Option<&str>) -> UserApplicationEntry {
        built_entry(id, repository, APPROVED)
    }

    fn built_entry(id: &str, repository: Option<&str>, build: &str) -> UserApplicationEntry {
        UserApplicationEntry {
            build_id: build.to_owned(),
            build_inputs: None,
            application: RepositoryApplication {
                id: id.to_owned(),
                repository: repository.map(str::to_owned),
                title: id.to_owned(),
                description: String::new(),
                keywords: Vec::new(),
                locales: Default::default(),
                artifact: format!("app-{id}"),
                icon_png: Vec::new(),
                width: 640,
                height: 480,
                background: false,
                open_path: false,
                command_argv: false,
                xwayland: false,
                type_ahead: false,
                noninteractive: false,
                unlisted: false,
                open_types: Vec::new(),
                open_extensions: Vec::new(),
                places: Vec::new(),
                capabilities: Default::default(),
            },
        }
    }

    fn approved(repository: &str, apps: &[&str]) -> Approvals {
        Approvals {
            repositories: BTreeMap::from([(
                RepositoryName::parse(repository).unwrap(),
                ApprovedRepository::new(
                    APPROVED,
                    RiskLevel::IsolatedOffline,
                    apps.iter()
                        .map(|app| ((*app).to_owned(), ApprovedAppCapabilities::default()))
                        .collect(),
                    BTreeSet::new(),
                    1,
                )
                .unwrap(),
            )]),
        }
    }

    #[test]
    fn schema_one_and_two_parse_trust_and_unreadable_lists_count_every_app_as_external() {
        let (_home, parsed, listing) = written(
            r#"{"schema": 1, "repositories": [
                {"name": "our-apps", "url": "https://example.invalid/team/our-apps.git"},
                {"name": "tools", "url": "git@example.invalid:me/tools.git", "branch": "stable"}
            ]}"#,
        );
        let expected_v1 = entries(&[
            ("our-apps", ListedRepository::co_dev()),
            ("tools", ListedRepository::co_dev()),
        ]);
        assert_eq!(parsed.expect("schema 1 parses"), expected_v1);
        assert_eq!(
            listing,
            listed(
                &[
                    ("our-apps", ListedRepository::co_dev()),
                    ("tools", ListedRepository::co_dev())
                ],
                Some(Approvals::default())
            )
        );
        assert!(!listing.unlists("tools"));
        assert!(listing.unlists("removed"));
        assert!(!listing.is_external_repository("our-apps"));
        assert!(!listing.is_external_repository("tools"));
        assert!(!listing.is_external_repository("removed"));

        let (_home, parsed, listing) = written(&format!(
            r#"{{"schema": 2, "repositories": [
                {{"name": "community", "url": "https://example.invalid/community/apps.git", "trust": "external", "approved_commit": "{APPROVED}"}},
                {{"name": "our-apps", "url": "https://example.invalid/team/our-apps.git", "branch": "main", "trust": "co_dev"}},
                {{"name": "tools", "url": "git@example.invalid:me/tools.git", "branch": null, "trust": "external", "approved_commit": null}},
                {{"name": "short", "url": "https://example.invalid/short.git", "trust": "external", "approved_commit": "0123456789"}},
                {{"name": "odd", "url": "https://example.invalid/odd.git", "trust": "external", "approved_commit": 5}}
            ]}}"#
        ));
        let expected_v2 = entries(&[
            ("community", ListedRepository::external(Some(APPROVED))),
            ("our-apps", ListedRepository::co_dev()),
            ("tools", ListedRepository::external(None)),
            ("short", ListedRepository::external(None)),
            ("odd", ListedRepository::external(None)),
        ]);
        assert_eq!(parsed.expect("schema 2 parses"), expected_v2);
        assert!(!listing.unlists("community"));
        assert!(!listing.unlists("our-apps"));
        assert!(listing.unlists("removed"));
        assert!(listing.is_external_repository("community"));
        assert!(listing.is_external_repository("tools"));
        assert!(!listing.is_external_repository("our-apps"));
        assert!(!listing.is_external_repository("removed"));
        assert!(listing.is_external(&sample_entry("ext", Some("community")).application));
        assert!(!listing.is_external(&sample_entry("codev", Some("our-apps")).application));
        assert!(!listing.is_external(&sample_entry("unlisted", Some("removed")).application));
        assert!(!listing.is_external(&sample_entry("manual", None).application));

        let RepositoryListing::Listed(read) = &listing else {
            panic!("the list is readable");
        };
        let mut toggled = read.clone();
        toggled
            .repositories
            .insert("community".to_owned(), ListedRepository::co_dev());
        assert_ne!(listing, RepositoryListing::Listed(toggled));
        let mut approved_other = read.clone();
        approved_other.repositories.insert(
            "community".to_owned(),
            ListedRepository::external(Some(OLDER)),
        );
        assert_ne!(listing, RepositoryListing::Listed(approved_other));

        let missing = tempfile::tempdir().expect("a home");
        assert_eq!(
            RepositoryListing::read(missing.path()),
            listed(&[], Some(Approvals::default()))
        );

        for unreadable in [
            "not json",
            r#"{"schema": 0, "repositories": []}"#,
            r#"{"schema": 3, "repositories": []}"#,
            r#"{"schema": 1, "repositories": [], "later": true}"#,
            r#"{"schema": 1, "repositories": [{"name": "a", "url": "https://example.invalid/a.git", "mirror": "m"}]}"#,
            r#"{"schema": 1, "repositories": [{"name": "a", "url": "https://example.invalid/a.git", "trust": "external"}]}"#,
            r#"{"schema": 2, "repositories": [{"name": "a", "url": "https://example.invalid/a.git"}]}"#,
            r#"{"schema": 2, "repositories": [{"name": "a", "url": "https://example.invalid/a.git", "trust": null}]}"#,
            r#"{"schema": 2, "repositories": [{"name": "a", "url": "https://example.invalid/a.git", "trust": "trusted"}]}"#,
            r#"{"schema": 2, "repositories": [{"name": "a", "url": "https://example.invalid/a.git", "trust": "External"}]}"#,
            r#"{"schema": 2, "repositories": [], "extra": true}"#,
            r#"{"schema": 2, "repositories": [{"name": "a", "url": "https://example.invalid/a.git", "trust": "external", "extra": 1}]}"#,
            r#"{"schema": 2, "repositories": [{"name": "a", "url": "https://example.invalid/a.git", "trust": "external"}, {"name": "a", "url": "https://example.invalid/b.git", "trust": "co_dev"}]}"#,
        ] {
            let (_home, parsed, listing) = written(unreadable);
            assert!(parsed.is_err(), "{unreadable}");
            assert_eq!(listing, RepositoryListing::Unknown, "{unreadable}");
            assert!(!listing.unlists("anything"), "{unreadable}");
            assert!(
                !listing.withholds(&built_entry("x", Some("anything"), OLDER)),
                "{unreadable}"
            );
            assert!(listing.is_external_repository("anything"), "{unreadable}");
            assert!(listing.is_external(&sample_entry("x", Some("anything")).application));
            assert!(!listing.is_external(&sample_entry("manual", None).application));
        }
    }

    #[test]
    fn only_unlisted_and_unapproved_entries_are_withheld() {
        let user_entries = [
            sample_entry("kept", Some("listed")),
            sample_entry("ext", Some("community")),
            sample_entry("gone", Some("removed")),
            sample_entry("manual", None),
        ]
        .into_iter()
        .map(|entry| (entry.application.id.clone(), entry))
        .collect::<BTreeMap<_, _>>();
        let listing = listed(
            &[
                ("listed", ListedRepository::co_dev()),
                ("community", ListedRepository::external(Some(APPROVED))),
            ],
            Some(approved("community", &["ext"])),
        );
        assert_eq!(
            listed_user_applications(&user_entries, &listing)
                .keys()
                .collect::<Vec<_>>(),
            ["ext", "kept", "manual"]
        );
        assert_eq!(
            withheld_user_applications(&user_entries, &listing),
            names(&["gone"])
        );
        assert_eq!(
            external_user_applications(&user_entries, &listing),
            names(&["ext"])
        );
        assert!(matches!(
            listed_user_applications(&user_entries, &RepositoryListing::Unknown),
            Cow::Borrowed(_)
        ));
        assert_eq!(
            external_user_applications(&user_entries, &RepositoryListing::Unknown),
            names(&["ext", "gone", "kept"]),
            "an unreadable list counts every repository app as external"
        );
        assert_eq!(
            withheld_user_applications(&user_entries, &listed(&[], Some(Approvals::default()))),
            names(&["ext", "gone", "kept"])
        );
    }

    /// Guards that an external repo's build (approved commit's or older) runs only while its
    /// declared capabilities stay within the approved commit's record; co-dev entries run
    /// regardless of build.
    #[test]
    fn an_external_entry_runs_only_within_what_the_person_approved() {
        let external = |approved: Option<&str>, approvals: Option<Approvals>| {
            listed(
                &[
                    ("community", ListedRepository::external(approved)),
                    ("own", ListedRepository::co_dev()),
                ],
                approvals,
            )
        };
        let at_approved = built_entry("notes", Some("community"), APPROVED);
        let older = built_entry("notes", Some("community"), OLDER);
        let record = Some(approved("community", &["notes"]));

        assert!(!external(Some(APPROVED), record.clone()).withholds(&at_approved));
        for approvals in [Some(Approvals::default()), None] {
            assert!(external(Some(APPROVED), approvals).withholds(&at_approved));
        }
        let mut unconfined = at_approved.clone();
        unconfined.application.capabilities.host_access = true;
        assert!(external(Some(APPROVED), record.clone()).withholds(&unconfined));
        let mut in_background = at_approved.clone();
        in_background.application.background = true;
        assert!(external(Some(APPROVED), record.clone()).withholds(&in_background));
        // An older build keeps running while the approved commit builds...
        assert!(!external(Some(APPROVED), record.clone()).withholds(&older));
        // ...but not once the approved commit narrowed what the app may do.
        let mut networked = older.clone();
        networked.application.capabilities.network =
            crate::desktop_protocol::NetworkCapability::Internet;
        assert!(external(Some(APPROVED), record.clone()).withholds(&networked));
        let mut background = older.clone();
        background.application.background = true;
        assert!(external(Some(APPROVED), record.clone()).withholds(&background));
        let mut windowless = older.clone();
        windowless.application.noninteractive = true;
        assert!(external(Some(APPROVED), record.clone()).withholds(&windowless));
        let other = built_entry("other", Some("community"), OLDER);
        assert!(external(Some(APPROVED), record.clone()).withholds(&other));
        assert!(external(Some(APPROVED), None).withholds(&older));
        assert!(external(Some(APPROVED), Some(Approvals::default())).withholds(&older));
        assert!(external(None, record.clone()).withholds(&at_approved));
        assert!(external(None, record.clone()).withholds(&older));
        assert!(external(Some(OLDER.replace('8', "7").as_str()), record.clone()).withholds(&older));
        let own = built_entry("own-app", Some("own"), OLDER);
        assert!(!external(None, None).withholds(&own));
    }

    /// The approvals record is read beside the list, and one that cannot be
    /// read is told apart from one that records nothing.
    #[test]
    fn the_approvals_record_is_read_beside_the_list() {
        let list = format!(
            r#"{{"schema": 2, "repositories": [{{"name": "community", "url": "https://example.invalid/c.git", "trust": "external", "approved_commit": "{APPROVED}"}}]}}"#
        );
        let (home, _, listing) = written(&list);
        let RepositoryListing::Listed(read) = &listing else {
            panic!("the list is readable");
        };
        assert_eq!(read.approvals, Some(Approvals::default()));
        let record = approved("community", &["notes"]);
        seeddesk_atomic_file::write(
            home.path().join(approvals::APPROVALS_UNDER_HOME),
            render(&record),
        )
        .unwrap();
        let RepositoryListing::Listed(read) = RepositoryListing::read(home.path()) else {
            panic!("the list is readable");
        };
        assert_eq!(read.approvals, Some(record));
        // The theme programs' file approves them with the record it belongs
        // to; one that cannot be read approves none and takes nothing else.
        let mut record = approved("community", &["notes"]);
        let community = record.repositories.values_mut().next().unwrap();
        community.themes = BTreeSet::from(["neon".to_owned()]);
        let without = record.clone();
        for community in record.repositories.values_mut() {
            community.theme_modules = BTreeMap::from([("neon".to_owned(), "c".repeat(64))]);
        }
        seeddesk_atomic_file::write(
            home.path().join(approvals::APPROVALS_UNDER_HOME),
            render(&record),
        )
        .unwrap();
        let modules_file = home.path().join(theme_modules::THEME_MODULES_UNDER_HOME);
        for (written, expected) in [
            (
                theme_modules::render(&theme_modules::ThemeModules::of(&record)),
                &record,
            ),
            (b"{ not".to_vec(), &without),
            (br#"{"schema": 2, "repositories": {}}"#.to_vec(), &without),
        ] {
            seeddesk_atomic_file::write(&modules_file, written).unwrap();
            let RepositoryListing::Listed(read) = RepositoryListing::read(home.path()) else {
                panic!("the list is readable");
            };
            assert!(!read.withholds(
                "community",
                APPROVED,
                &sample_entry("notes", Some("community")).application
            ));
            assert_eq!(read.approvals.as_ref(), Some(expected));
        }
        seeddesk_atomic_file::write(home.path().join(approvals::APPROVALS_UNDER_HOME), "{ not")
            .unwrap();
        let RepositoryListing::Listed(read) = RepositoryListing::read(home.path()) else {
            panic!("the list is readable");
        };
        assert_eq!(read.approvals, None);
    }

    /// The watch follows the list's folder into existence and notices the
    /// list being replaced there, as Settings replaces it.
    #[test]
    fn a_watch_that_cannot_be_armed_says_so_until_it_is() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().join("not-yet");
        let mut state = RepositoryListingState::watching(&home);
        state.woken = true;
        assert!(!state.watched(), "nothing to watch exists");
        assert!(!RepositoryListingState::default().watched());
        std::fs::create_dir(&home).unwrap();
        assert!(!state.watched());
        state.watch.as_mut().unwrap().arm();
        assert!(state.watched());
        state.woken = false;
        assert!(!state.watched(), "the loop does not wake for it");
    }

    /// The list's folder made between the choice of what to watch and the
    /// watch itself: the watch is on the list's folder all the same, and one
    /// that never settles counts as failed.
    #[test]
    fn a_folder_made_while_the_watch_is_made_is_watched() {
        let home = tempfile::tempdir().expect("a home");
        let folder = home.path().join(REPOSITORY_LIST_FOLDER_UNDER_HOME);
        let mut watch = RepositoryListWatch::unarmed(home.path());
        let mut looks = 0;
        watch.arm_at(|| {
            looks += 1;
            let nearest = [folder.as_path(), home.path()]
                .into_iter()
                .find(|path| path.is_dir());
            let nearest = nearest.map(Path::to_owned);
            if looks == 1 {
                fs::create_dir_all(&folder).expect("the list's folder");
            }
            nearest
        });
        let watched = watch.watched.as_ref().map(|(folder, _)| folder.clone());
        assert_eq!(watched.as_ref(), Some(&folder));
        watch.take();
        seeddesk_atomic_file::write(home.path().join(REPOSITORY_LIST_UNDER_HOME), "{}")
            .expect("write the list");
        assert!(watch.take(), "a change in it is noticed");
        // Gone in between, the same the other way.
        let mut looks = 0;
        watch.arm_at(|| {
            looks += 1;
            let nearest = [folder.as_path(), home.path()]
                .into_iter()
                .find(|path| path.is_dir());
            let nearest = nearest.map(Path::to_owned);
            if looks == 1 {
                fs::remove_dir_all(&folder).expect("the list's folder");
            }
            nearest
        });
        let watched = watch.watched.as_ref().map(|(folder, _)| folder.clone());
        assert_eq!(watched.as_deref(), Some(home.path()));
        let mut turn = false;
        watch.arm_at(|| {
            turn = !turn;
            Some(if turn {
                home.path().to_owned()
            } else {
                home.path().join(".config")
            })
        });
        assert!(!watch.armed(), "one that never settles");
    }

    #[test]
    fn the_watch_notices_the_list_being_made_and_replaced() {
        let home = tempfile::tempdir().expect("a home");
        let mut watch = RepositoryListWatch::new(home.path()).expect("a watch");
        assert!(!watch.take());
        fs::create_dir_all(home.path().join(REPOSITORY_LIST_FOLDER_UNDER_HOME))
            .expect("the list's folder");
        assert!(watch.take(), "making the list's folder is a change");
        assert_eq!(
            watch.watched.as_ref().map(|(folder, _)| folder.clone()),
            Some(home.path().join(REPOSITORY_LIST_FOLDER_UNDER_HOME)),
            "the watch moved to the list's own folder"
        );
        seeddesk_atomic_file::write(
            home.path().join(REPOSITORY_LIST_UNDER_HOME),
            r#"{"schema": 2, "repositories": [{"name": "tools", "url": "https://example.invalid/tools.git", "trust": "external"}]}"#,
        )
        .expect("write the list");
        assert!(watch.take(), "replacing the list is a change");
        assert!(!watch.take());
        seeddesk_atomic_file::write(
            home.path().join(REPOSITORY_LIST_UNDER_HOME),
            r#"{"schema": 2, "repositories": [{"name": "tools", "url": "https://example.invalid/tools.git", "trust": "co_dev"}]}"#,
        )
        .expect("toggle trust mode");
        assert!(watch.take(), "toggling trust mode is a change");
        assert!(!watch.take());
        let permissions = home
            .path()
            .join(seeddesk_asset_approvals::theme_permissions::UNDER_HOME);
        seeddesk_atomic_file::write(&permissions, "{}").unwrap();
        assert!(watch.take(), "the first theme decision is a change");
        std::fs::remove_file(permissions).unwrap();
        assert!(watch.take(), "withdrawing all theme decisions is a change");
    }
}

//! The persistent user application layer.
//!
//! The generation declares which applications a desktop has: its own static
//! registry and the repository app catalog it was built with. The machine a
//! person runs SeedDesk on may add applications built from elsewhere. This is
//! the broker's half of that: one layer of catalog entries and the executables
//! behind them, kept in the broker's durable state beside the desktop store,
//! and laid over whatever catalog the active generation brought — when the
//! session starts, after every activation, and whenever the layer itself
//! changes.
//!
//! The layer names no application and no source. Which entries it holds is
//! the caller's decision, made through the generation-control command that
//! installs, replaces and removes entries; what the broker owns is copying
//! the executables, probing their build identities, keeping the bytes, and
//! the rules for how a layer entry meets the generation's own entries. A layer
//! entry never stands in for one of SeedDesk's own: the desktop starts its own
//! applications by ID for its system flows and grants them their services by
//! ID, and a person finds them by name. So an entry with the ID of an
//! application the generation declares or catalogs as its own, or with the
//! title of such a catalogued one in any language, is refused beside that
//! generation: kept, and laid over by the first generation without such an
//! application. An entry asking to be left out of Start, search and Open
//! with, which only SeedDesk's own programs may, is never laid over. A
//! catalog entry an app preview brought from an asset repository is no
//! application of SeedDesk's own: the layer's entry of the same ID or title
//! replaces it, as the installed build of a previewed app does. A file type or
//! extension a `CoDev` (or non-repository) layer entry claims is claimed by no
//! generation entry any more; an `External` repository layer entry never strips
//! claims from built-in or `CoDev` entries; it keeps only types no built-in or
//! `CoDev` claim covers, by the same ranking as `catalog.rs`, and no
//! extensions. Two layer entries may not claim the same one.
//!
//! What a layer entry is, and what the generation is told about it, is an
//! ordinary repository catalog entry: the generation is handed one catalog
//! with each entry's source repository preserved for presentation.

use super::*;
use crate::build_identity::UNIDENTIFIED_BUILD_ID;
use crate::desktop_protocol::{
    repository_application_spec, repository_application_specs, RepositoryApplication,
    REPOSITORY_CATALOG_SCHEMA,
};

/// The directory beside the durable desktop store the layer is kept in.
pub(super) const USER_APPLICATION_STORE: &str = crate::locations::USER_APPLICATION_STORE_NAME;
/// The layer's document inside its store: which entries it holds, and which
/// directory of the store holds their executables.
const USER_APPLICATION_DOCUMENT: &str = crate::locations::USER_APPLICATION_DOCUMENT_NAME;
/// Raised whenever the document's shape changes. A document of another schema
/// describes a layer this broker cannot read and must leave unchanged.
const USER_APPLICATION_LAYER_SCHEMA: u32 = 1;
/// The most bytes the broker reads back out of the layer's document: its
/// entries are bounded by the catalog's own limits, icons included, which
/// base64 makes a third larger.
const MAX_USER_APPLICATION_DOCUMENT_BYTES: u64 = 8 * 1024 * 1024;
/// Every directory of executables the store holds is named this, followed by
/// a UUID, so the one the document names is the only one a start keeps.
const USER_APPLICATION_EXECUTABLES_PREFIX: &str =
    crate::locations::USER_APPLICATION_EXECUTABLES_PREFIX;
/// A document being written is named this, followed by a UUID, until the one
/// rename that makes it the layer.
const USER_APPLICATION_DOCUMENT_STAGING_PREFIX: &str =
    crate::locations::USER_APPLICATION_DOCUMENT_STAGING_PREFIX;
/// Registry subdirectory for layer executables, kept separate from generation artifacts (named by
/// artifact alone) so replaced preview entries keep their bytes and return when the layer lets go.
pub(super) const REGISTRY_USER_APPLICATIONS: &str = crate::locations::USER_APPLICATION_STORE_NAME;

/// Where the layer is kept: beside the durable desktop store, in the
/// root-owned directory a launch never resets, because it holds what the
/// person installed rather than what this run of SeedDesk brought.
pub(super) fn user_application_store_beside(desktop_store: &Path) -> PathBuf {
    desktop_store.with_file_name(USER_APPLICATION_STORE)
}

/// One entry of the layer: a repository catalog entry, and the build
/// identity the executable behind it answers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UserApplicationEntry {
    pub(super) build_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) build_inputs: Option<String>,
    pub(super) application: RepositoryApplication,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct UserApplicationDocument {
    schema: u32,
    /// The directory of the store holding one executable per entry, named by
    /// the entry's artifact.
    executables: String,
    /// In ID order, each ID once.
    entries: Vec<UserApplicationEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UserApplicationSummary {
    pub(super) id: String,
    pub(super) repository: Option<String>,
    pub(super) build_id: String,
    pub(super) build_inputs: Option<String>,
    /// Whether launches of this ID start this entry now. An entry the active
    /// generation leaves no room for, or refuses beside its own applications,
    /// is kept, and laid over again by the next generation that takes it.
    pub(super) laid_over: bool,
    /// A preview temporarily hides this persistent identity. Its installation
    /// status must not follow the temporary registry.
    #[serde(default)]
    pub(super) preview_suppressed: bool,
}

#[derive(Debug)]
pub(super) struct UserApplicationLayer {
    /// Where the layer is kept, or why this session has nowhere to keep one.
    store: std::result::Result<PathBuf, String>,
    executables: Option<String>,
    pub(super) entries: BTreeMap<String, UserApplicationEntry>,
    /// Which asset repositories the person lists. An entry from one it no
    /// longer names stays here, and is laid over no desktop
    /// ([`listed_user_applications`]).
    pub(super) listing: RepositoryListing,
    current_builds: CurrentBuilds,
}

/// The file beside the layer's document that keeps [`CurrentBuilds`]. Its
/// own file rather than a field of the document, so a broker that predates
/// it reads the layer as before.
const USER_APPLICATION_CURRENT_BUILDS: &str = "current-builds.json";
/// Raised whenever [`CurrentBuilds`]'s shape changes. A record of another
/// schema is read as no record.
const USER_APPLICATION_CURRENT_BUILDS_SCHEMA: u32 = 1;
/// The most bytes read back out of [`USER_APPLICATION_CURRENT_BUILDS`]: one
/// ID and one build-input key per entry the layer can hold.
const MAX_USER_APPLICATION_CURRENT_BUILDS_BYTES: u64 = 64 * 1024;

/// Persists entries whose build the guardian confirmed for this SeedDesk build so same-build
/// sessions start at once; holds background halves after updates to avoid crash-restart
/// notification loops (windows start anyway), and ignores records for other builds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CurrentBuilds {
    schema: u32,
    seeddesk: String,
    /// Each entry whose build was found made for it, by ID, with the
    /// build-input key that build has: a build the installer later replaces
    /// with a different key is no longer confirmed.
    current: BTreeMap<String, String>,
    /// Entries whose rebuild for it failed, whose person has been told so.
    told: BTreeSet<String>,
}

impl CurrentBuilds {
    fn none_for(seeddesk: &str) -> Self {
        Self {
            schema: USER_APPLICATION_CURRENT_BUILDS_SCHEMA,
            seeddesk: seeddesk.to_owned(),
            current: BTreeMap::new(),
            told: BTreeSet::new(),
        }
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct ConfirmedBuilds {
    /// Entries newly confirmed, whose held background halves may start.
    pub(super) started: Vec<String>,
    /// Entries whose rebuild failed, the person not yet told: by ID, with
    /// the title to tell them by.
    pub(super) tell: Vec<(String, String)>,
}

/// Reads the kept record of current builds for `seeddesk`: no record, an
/// unreadable one or one of another build confirms nothing.
fn read_current_builds(store: &Path, seeddesk: &str) -> CurrentBuilds {
    let path = store.join(USER_APPLICATION_CURRENT_BUILDS);
    let read = (|| -> Result<Option<CurrentBuilds>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_USER_APPLICATION_CURRENT_BUILDS_BYTES,
            "not a regular file of a plausible size"
        );
        let mut encoded = Vec::new();
        file.take(MAX_USER_APPLICATION_CURRENT_BUILDS_BYTES + 1)
            .read_to_end(&mut encoded)?;
        Ok(Some(serde_json::from_slice(&encoded)?))
    })();
    match read {
        Ok(Some(record))
            if record.schema == USER_APPLICATION_CURRENT_BUILDS_SCHEMA
                && record.seeddesk == seeddesk =>
        {
            record
        }
        Ok(_) => CurrentBuilds::none_for(seeddesk),
        Err(error) => {
            warn!(
                event = "user_application_current_builds_unreadable",
                path = %path.display(),
                error = %format_args!("{error:#}"),
                "every asset repository app's background half waits until the guardian confirms its build again"
            );
            CurrentBuilds::none_for(seeddesk)
        }
    }
}

/// Keeps `record` beside the layer's document, replacing the one there in
/// one rename. A record lost to a power loss only holds halves back until
/// the guardian confirms their builds again.
fn write_current_builds(store: &Path, record: &CurrentBuilds) -> Result<()> {
    let staging = store.join(format!(
        "{USER_APPLICATION_DOCUMENT_STAGING_PREFIX}{}",
        Uuid::new_v4()
    ));
    let encoded = serde_json::to_vec(record).context("encode the current builds")?;
    let written = (|| -> Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&staging)
            .with_context(|| format!("create {}", staging.display()))?;
        file.write_all(&encoded)
            .context("write the current builds")?;
        fs::rename(&staging, store.join(USER_APPLICATION_CURRENT_BUILDS))
            .context("keep the current builds")?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&staging);
    }
    written
}

impl UserApplicationLayer {
    /// Opens the layer without ever failing session startup: an unusable store yields an empty
    /// layer that refuses reads/changes while preserving unreadable documents (e.g. from a newer
    /// SeedDesk). Cleans up staging files and superseded executables only when a readable document
    /// is present.
    pub(super) fn open(store: PathBuf) -> Self {
        let opened = (|| -> Result<Option<UserApplicationDocument>> {
            prepare_user_application_store(&store)?;
            let document = match read_user_application_document(&store) {
                Ok(document) => {
                    remove_unkept_user_application_versions(
                        &store,
                        document
                            .as_ref()
                            .map(|document| document.executables.as_str()),
                    );
                    document
                }
                Err(error) => {
                    error!(
                        event = "user_application_layer_unreadable",
                        path = %store.join(USER_APPLICATION_DOCUMENT).display(),
                        error = %format_args!("{error:#}"),
                        "this session starts with no user applications and keeps the store's files"
                    );
                    return Err(error).context(
                        "the saved user applications could not be read and were left unchanged",
                    );
                }
            };
            Ok(document)
        })();
        match opened {
            Ok(document) => {
                let (executables, entries) = document.map_or_else(
                    || (None, BTreeMap::new()),
                    |document| {
                        (
                            Some(document.executables),
                            document
                                .entries
                                .into_iter()
                                .map(|entry| (entry.application.id.clone(), entry))
                                .collect(),
                        )
                    },
                );
                info!(
                    event = "user_application_layer_opened",
                    path = %store.display(),
                    entries = entries.len()
                );
                let current_builds = read_current_builds(&store, crate::build_id());
                let held = entries
                    .values()
                    .filter(|entry| {
                        entry.application.background
                            && entry.application.repository.is_some()
                            && entry.build_inputs.as_ref().is_some_and(|inputs| {
                                current_builds.current.get(&entry.application.id) != Some(inputs)
                            })
                    })
                    .map(|entry| entry.application.id.as_str())
                    .collect::<Vec<_>>();
                if !held.is_empty() {
                    info!(
                        event = "background_halves_held",
                        applications = ?held,
                        seeddesk = crate::build_id(),
                        "their installed builds are not yet confirmed made for this SeedDesk build; each starts once its rebuild is installed"
                    );
                }
                Self {
                    store: Ok(store),
                    executables,
                    entries,
                    listing: RepositoryListing::default(),
                    current_builds,
                }
            }
            Err(error) => {
                error!(
                    event = "user_application_layer_unavailable",
                    path = %store.display(),
                    error = %format_args!("{error:#}"),
                    "this session lays no user applications over its desktop and refuses to change them"
                );
                Self {
                    store: Err(format!("{error:#}")),
                    executables: None,
                    entries: BTreeMap::new(),
                    listing: RepositoryListing::default(),
                    current_builds: CurrentBuilds::none_for(crate::build_id()),
                }
            }
        }
    }

    pub(super) fn store(&self) -> Result<&Path> {
        self.store.as_deref().map_err(|reason| {
            anyhow!("the saved user applications are unavailable and were left unchanged: {reason}")
        })
    }

    pub(super) fn executables(&self) -> Option<&str> {
        self.executables.as_deref()
    }

    /// Takes up a change that was committed to the session and to the store.
    pub(super) fn adopt(
        &mut self,
        entries: BTreeMap<String, UserApplicationEntry>,
        executables: Option<String>,
    ) {
        self.entries = entries;
        self.executables = executables;
    }

    /// Whether `id`'s background half waits for guardian confirmation for this SeedDesk build; only
    /// asset-repository entries with a background half and a known build-input key wait.
    pub(super) fn awaits_current_build(&self, id: &str) -> bool {
        let Some(entry) = self.entries.get(id) else {
            return false;
        };
        let Some(inputs) = entry.build_inputs.as_ref() else {
            return false;
        };
        entry.application.background
            && entry.application.repository.is_some()
            && self.current_builds.current.get(id) != Some(inputs)
    }

    /// Records guardian build confirmations (`current`: id -> build-input key) and rebuild failures
    /// (`failed`) for `seeddesk`. Refuses if `seeddesk` mismatches this broker's build (SeedDesk
    /// restarted), and ignores entries awaiting nothing or with a different key.
    pub(super) fn confirm_current_builds(
        &mut self,
        seeddesk: &str,
        current: &BTreeMap<String, String>,
        failed: &BTreeSet<String>,
    ) -> Result<ConfirmedBuilds> {
        let store = self.store()?.to_path_buf();
        ensure!(
            seeddesk == self.current_builds.seeddesk,
            "the guardian judged the builds against SeedDesk build {seeddesk}, but this one is {}",
            self.current_builds.seeddesk
        );
        let mut record = self.current_builds.clone();
        let mut confirmed = ConfirmedBuilds::default();
        for (id, inputs) in current {
            let Some(entry) = self.entries.get(id) else {
                continue;
            };
            if entry.build_inputs.as_ref() != Some(inputs) {
                continue;
            }
            let held = self.awaits_current_build(id);
            if record.current.insert(id.clone(), inputs.clone()).as_ref() != Some(inputs) {
                record.told.remove(id);
                if held {
                    confirmed.started.push(id.clone());
                }
            }
        }
        for id in failed {
            if current.contains_key(id) || record.told.contains(id) {
                continue;
            }
            let Some(entry) = self.entries.get(id) else {
                continue;
            };
            let still_held = entry.application.background
                && entry.application.repository.is_some()
                && entry
                    .build_inputs
                    .as_ref()
                    .is_some_and(|inputs| record.current.get(id) != Some(inputs));
            if still_held {
                record.told.insert(id.clone());
                confirmed
                    .tell
                    .push((id.clone(), entry.application.title.clone()));
            }
        }
        record.current.retain(|id, _| self.entries.contains_key(id));
        record.told.retain(|id| self.entries.contains_key(id));
        if record != self.current_builds {
            write_current_builds(&store, &record)?;
            self.current_builds = record;
        }
        Ok(confirmed)
    }

    pub(super) fn summary(
        &self,
        registry: &ApplicationRegistry,
        preview_suppressed: impl Fn(&str) -> bool,
    ) -> Vec<UserApplicationSummary> {
        self.entries
            .values()
            .map(|entry| UserApplicationSummary {
                id: entry.application.id.clone(),
                repository: entry.application.repository.clone(),
                build_id: entry.build_id.clone(),
                build_inputs: entry.build_inputs.clone(),
                laid_over: registry.user_layer.laid.contains(&entry.application.id),
                preview_suppressed: preview_suppressed(&entry.application.id),
            })
            .collect()
    }
}

/// Validates layer entries as one catalog (valid IDs/artifacts/text, unique IDs and titles,
/// non-overlapping file claims, bounded icons) and requires each to name the build identity its
/// executable answers.
pub(super) fn validate_user_application_entries(
    entries: &BTreeMap<String, UserApplicationEntry>,
) -> Result<()> {
    if entries.len() > MAX_REPOSITORY_APPLICATIONS {
        bail!("the user application layer may hold at most {MAX_REPOSITORY_APPLICATIONS} applications");
    }
    for (identifier, entry) in entries {
        ensure!(
            entry.application.id == *identifier,
            "user application {identifier:?} is recorded under another ID"
        );
        ensure!(
            valid_repository_app_id(identifier),
            "user application ID {identifier:?} is not a valid application ID"
        );
        if let Some(inputs) = &entry.build_inputs {
            ensure!(
                inputs.len() == 64
                    && inputs
                        .bytes()
                        .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f')),
                "user application {identifier:?} has an invalid build-input identity"
            );
        }
        validate_build_identity(&entry.build_id)
            .with_context(|| format!("user application {identifier:?}"))?;
        ensure!(
            entry.build_id != UNIDENTIFIED_BUILD_ID,
            "user application {identifier:?} names an unidentified build"
        );
    }
    let Some(first) = entries.values().next() else {
        return Ok(());
    };
    validate_repository_catalog(&RepositoryCatalog {
        schema: REPOSITORY_CATALOG_SCHEMA,
        build_id: first.build_id.clone(),
        applications: entries
            .values()
            .map(|entry| entry.application.clone())
            .collect(),
    })
    .context("the user application layer is not a valid set of applications")
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct LaidUserApplications {
    pub(super) laid: BTreeSet<String>,
    /// The subset of `laid` whose repository was listed as External when the
    /// catalog was composed.
    pub(super) external: BTreeSet<String>,
    /// The generation's entries of asset repository apps a preview brought
    /// that the layer hides: replaced by an entry of the same ID, or hidden by
    /// one of the same title. SeedDesk's own entries are never among them.
    pub(super) withheld: BTreeSet<String>,
    /// Layer entries refused beside this generation's own apps (matching a declared/catalogued ID,
    /// a catalogued title, or hidden from Start, search, and Open with), mapped to user-facing
    /// reasons.
    pub(super) refused: BTreeMap<String, String>,
    /// The layer's entries this generation leaves no room for, with why.
    pub(super) set_aside: BTreeMap<String, String>,
}

/// Refusal message marker formatted as `user application "<id>" <this>: <reason>`; parsed by the
/// Mutator installer (`asset_repositories/user_layer.rs`), so the shape must stay unchanged.
pub(super) const REFUSED_BESIDE_OWN_APPLICATIONS: &str =
    "may not stand beside SeedDesk's own applications";

/// Returns why `entry` cannot coexist with the generation's own apps (`declared` IDs, `catalogued`
/// SeedDesk app IDs, and `titles` mapping lower-cased localized titles to canonical titles).
fn refused_beside_generation(
    entry: &RepositoryApplication,
    declared: &BTreeSet<&str>,
    catalogued: &BTreeSet<&str>,
    titles: &BTreeMap<String, &str>,
) -> Option<String> {
    if declared.contains(entry.id.as_str()) {
        return Some(
            "SeedDesk has a program of its own with the same ID, which an app from elsewhere may not replace"
                .to_owned(),
        );
    }
    if catalogued.contains(entry.id.as_str()) {
        return Some(
            "SeedDesk has an app of its own with the same ID, which an app from elsewhere may not replace"
                .to_owned(),
        );
    }
    if let Some(own) = shown_titles(entry).find_map(|title| titles.get(&title)) {
        return Some(format!(
            "SeedDesk's own app \u{201c}{own}\u{201d} has the same name, which an app from elsewhere may not take"
        ));
    }
    if entry.unlisted {
        return Some(
            "it asks to be left out of Start, search and Open with, which only SeedDesk's own programs may do"
                .to_owned(),
        );
    }
    None
}

fn shown_titles(application: &RepositoryApplication) -> impl Iterator<Item = String> + '_ {
    std::iter::once(application.title.to_lowercase()).chain(
        application
            .locales
            .values()
            .filter_map(|locale| locale.title.as_ref())
            .map(|title| title.to_lowercase()),
    )
}

/// Overlays `entries` onto the generation catalog without ever failing the generation: refuses
/// entries matching SeedDesk's own IDs, catalogued/OWN_PROGRAM_TITLES titles (any locale), or
/// hidden from Start/search/Open with, replaces/hides matching previews, and sets aside the whole
/// layer on capacity overflow.
/// CoDev/non-repository entries override generation file claims, whereas External entries drop all
/// extensions and any type outranking built-ins, kept previews, or CoDev claims.
pub(super) fn lay_user_applications(
    generation: &RepositoryCatalog,
    entries: &BTreeMap<String, UserApplicationEntry>,
    manifest: &GenerationManifest,
    listing: &RepositoryListing,
) -> (RepositoryCatalog, LaidUserApplications) {
    let declared = manifest
        .applications
        .iter()
        .map(|spec| spec.id.as_str())
        .collect::<BTreeSet<_>>();
    let own = || {
        generation
            .applications
            .iter()
            .filter(|application| application.repository.is_none())
    };
    let catalogued = own()
        .map(|application| application.id.as_str())
        .collect::<BTreeSet<_>>();
    let mut titles = BTreeMap::new();
    for application in own() {
        for title in shown_titles(application) {
            titles.entry(title).or_insert(application.title.as_str());
        }
    }
    // The desktop's own programs, such as the Mutator, have rows in Start
    // without a catalogue entry; their names are SeedDesk's as well.
    for title in seeddesk_core::repository_apps::OWN_PROGRAM_TITLES {
        titles.entry(title.to_lowercase()).or_insert(title);
    }
    let mut refused = BTreeMap::new();
    let mut applied = Vec::new();
    for (identifier, entry) in entries {
        match refused_beside_generation(&entry.application, &declared, &catalogued, &titles) {
            Some(reason) => {
                refused.insert(identifier.clone(), reason);
            }
            None => applied.push(&entry.application),
        }
    }
    if applied.is_empty() {
        return (
            generation.clone(),
            LaidUserApplications {
                refused,
                ..LaidUserApplications::default()
            },
        );
    }

    let identifiers = applied
        .iter()
        .map(|application| application.id.as_str())
        .collect::<BTreeSet<_>>();
    let laid_titles = applied
        .iter()
        .map(|application| application.title.to_lowercase())
        .collect::<BTreeSet<_>>();
    let codev_claimed_types = applied
        .iter()
        .filter(|application| !listing.is_external(application))
        .flat_map(|application| application.open_types.iter().map(String::as_str))
        .collect::<BTreeSet<_>>();
    let codev_claimed_extensions = applied
        .iter()
        .filter(|application| !listing.is_external(application))
        .flat_map(|application| application.open_extensions.iter().map(String::as_str))
        .collect::<BTreeSet<_>>();
    let mut withheld = BTreeSet::new();
    let mut applications = Vec::new();
    for application in &generation.applications {
        if application.repository.is_some()
            && (identifiers.contains(application.id.as_str())
                || laid_titles.contains(&application.title.to_lowercase()))
        {
            withheld.insert(application.id.clone());
            continue;
        }
        let mut kept = application.clone();
        kept.open_types
            .retain(|declared| !codev_claimed_types.contains(declared.as_str()));
        kept.open_extensions
            .retain(|declared| !codev_claimed_extensions.contains(declared.as_str()));
        applications.push(kept);
    }
    // Claims held by kept generation entries (built-ins and unwithheld
    // previews) or CoDev layer entries are protected from External entries.
    let protected_types = applications
        .iter()
        .flat_map(|application| application.open_types.iter().cloned())
        .chain(codev_claimed_types.iter().map(|value| (*value).to_owned()))
        .collect::<BTreeSet<_>>();
    let mut laid_external = BTreeSet::new();
    for application in &applied {
        let mut kept = (*application).clone();
        if listing.is_external(application) {
            kept.open_types
                .retain(|declared| !outranks_a_protected_claim(declared, &protected_types));
            // Extension claims outrank all type claims and a file's MIME type is only known when
            // opened (e.g. unknown names holding text are `text/plain`), so External entries cannot
            // keep any extension safely.
            kept.open_extensions.clear();
            laid_external.insert(kept.id.clone());
        }
        applications.push(kept);
    }
    // The order every catalog the broker composes is kept in.
    applications.sort_by_cached_key(|application| {
        (application.title.to_lowercase(), application.id.clone())
    });
    let catalog = RepositoryCatalog {
        schema: generation.schema,
        build_id: generation.build_id.clone(),
        applications,
    };
    let fits = validate_repository_catalog(&catalog).and_then(|()| {
        let mut specs = manifest.applications.clone();
        specs.extend(repository_application_specs(
            &catalog,
            &manifest.repository_application_environment,
            manifest.repository_application_launcher.as_ref(),
        ));
        validate_application_registry(&specs)
    });
    if let Err(error) = fits {
        let reason = format!("this desktop has no room for the whole layer: {error:#}");
        let set_aside = identifiers
            .into_iter()
            .map(|identifier| (identifier.to_owned(), reason.clone()))
            .collect();
        return (
            generation.clone(),
            LaidUserApplications {
                refused,
                set_aside,
                ..LaidUserApplications::default()
            },
        );
    }
    (
        catalog,
        LaidUserApplications {
            laid: identifiers.into_iter().map(str::to_owned).collect(),
            external: laid_external,
            withheld,
            refused,
            set_aside: BTreeMap::new(),
        },
    )
}

/// Inverse of `RepositoryApplication::file_claim`
/// (`crates/seeddesk-core/src/desktop_protocol/catalog.rs`): checks if `declared` matches or
/// outranks any `protected` exact type, `k/*` wildcard, or `k/*+s` suffix (rejecting non-types).
/// Relies on lower-case inputs and `valid_open_type` forbidding `+` in family suffixes.
fn outranks_a_protected_claim(declared: &str, protected: &BTreeSet<String>) -> bool {
    let Some((kind, subtype)) = declared.split_once('/') else {
        return true;
    };
    protected.contains(declared)
        || protected.contains(&format!("{kind}/*"))
        || subtype
            .rsplit_once('+')
            .is_some_and(|(_, suffix)| protected.contains(&format!("{kind}/*+{suffix}")))
}

pub(super) struct LaidRepositoryCatalog {
    pub(super) generation: RepositoryCatalog,
    pub(super) repository: RepositoryCatalog,
    pub(super) laid: LaidUserApplications,
}

#[derive(Clone, Debug, Default)]
pub(super) struct RegistryUserLayer {
    /// Every layer entry's executable inside the registry's directory, laid
    /// over or set aside alike, so the next registry takes each one over by a
    /// link rather than a copy.
    pub(super) executables: BTreeMap<String, PathBuf>,
    pub(super) laid: BTreeSet<String>,
    /// The subset of `laid` that were laid as External under the repository
    /// listing in effect when this registry was built.
    pub(super) external: BTreeSet<String>,
    /// The generation's entries of asset repository apps a preview brought
    /// that the layer hides, kept with their executables so that letting a
    /// layer entry go brings them back.
    pub(super) withheld: BTreeMap<String, ActiveApplication>,
}

impl ApplicationRegistry {
    /// The generation's own entry for `identifier`, whether launches start it
    /// or the user layer hides it. Every registry transaction carries the
    /// generation's entries over from these, and lays the layer over again.
    pub(super) fn generation_entry(&self, identifier: &str) -> Option<&ActiveApplication> {
        if let Some(withheld) = self.user_layer.withheld.get(identifier) {
            return Some(withheld);
        }
        if self.user_layer.laid.contains(identifier) {
            return None;
        }
        self.applications.get(identifier)
    }

    pub(super) fn generation_entries(&self) -> BTreeMap<&str, &ActiveApplication> {
        self.applications
            .iter()
            .filter(|(identifier, _)| !self.user_layer.laid.contains(identifier.as_str()))
            .chain(&self.user_layer.withheld)
            .map(|(identifier, application)| (identifier.as_str(), application))
            .collect()
    }
}

/// Places each entry's executable from `sources` into the registry directory before overlaying.
/// Runs inside the short commit transaction by hard-linking executables already held and probed by
/// the prior registry or an off-loop snapshot.
pub(super) fn place_user_application_executables(
    registry: &mut ApplicationRegistry,
    entries: &BTreeMap<String, UserApplicationEntry>,
    sources: &BTreeMap<String, PathBuf>,
    deadline: Option<&OperationDeadline>,
) -> Result<()> {
    ensure!(
        registry.user_layer.executables.is_empty()
            && registry.user_layer.laid.is_empty()
            && registry.user_layer.external.is_empty()
            && registry.user_layer.withheld.is_empty(),
        "the user application layer is laid over a registry only once"
    );
    if entries.is_empty() {
        return Ok(());
    }
    let directory = create_registry_user_application_directory(&registry.directory)?;
    for (identifier, entry) in entries {
        if let Some(deadline) = deadline {
            deadline.check("place user application executables")?;
        }
        let source = sources.get(identifier).with_context(|| {
            format!("user application {identifier:?} has no executable this session holds")
        })?;
        let target = directory.join(&entry.application.artifact);
        copy_active_application(
            source,
            &target,
            BundledApplicationOrigin::ReusableSnapshot,
            deadline,
        )?;
        registry
            .user_layer
            .executables
            .insert(identifier.clone(), target);
    }
    Ok(())
}

/// The registry directory's subdirectory for the layer's executables,
/// traversable by the desktop user as the registry directory itself is.
fn create_registry_user_application_directory(registry: &Path) -> Result<PathBuf> {
    let directory = registry.join(REGISTRY_USER_APPLICATIONS);
    fs::create_dir(&directory).with_context(|| {
        format!(
            "create the user application directory {}",
            directory.display()
        )
    })?;
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o711))?;
    Ok(directory)
}

/// Applies `laid` entries to `registry` and stashes hidden preview apps in `withheld`, after
/// `place_user_application_executables`. Computes all updates before mutating `registry` so any
/// refusal leaves it unchanged.
pub(super) fn apply_laid_user_applications(
    registry: &mut ApplicationRegistry,
    entries: &BTreeMap<String, UserApplicationEntry>,
    laid: &LaidUserApplications,
    manifest: &GenerationManifest,
) -> Result<()> {
    ensure!(
        registry.user_layer.laid.is_empty()
            && registry.user_layer.external.is_empty()
            && registry.user_layer.withheld.is_empty(),
        "the user application layer is laid over a registry only once"
    );
    let mut applications = registry.applications.clone();
    let mut withheld = BTreeMap::new();
    for identifier in &laid.withheld {
        let hidden = applications.remove(identifier).with_context(|| {
            format!("the generation's application {identifier:?} the layer hides is not registered")
        })?;
        withheld.insert(identifier.clone(), hidden);
    }
    for identifier in &laid.laid {
        let entry = entries
            .get(identifier)
            .with_context(|| format!("laid user application {identifier:?} is not in the layer"))?;
        let executable = registry
            .user_layer
            .executables
            .get(identifier)
            .with_context(|| format!("user application {identifier:?} has no placed executable"))?
            .clone();
        let app_sandbox = entry
            .application
            .repository
            .as_ref()
            .map(|repository_name| {
                let trust = if laid.external.contains(identifier) {
                    RepositoryTrust::External
                } else {
                    RepositoryTrust::CoDev
                };
                application_sandbox::ApplicationSandboxMetadata {
                    repository_name: repository_name.clone(),
                    application_id: entry.application.id.clone(),
                    trust,
                    capabilities: entry.application.capabilities.clone(),
                }
            });
        let replaced = applications.insert(
            identifier.clone(),
            ActiveApplication {
                launcher_executable: None,
                launcher_registry_directory: None,
                cooperation_host_launcher: None,
                spec: repository_application_spec(
                    &entry.application,
                    &manifest.repository_application_environment,
                    manifest.repository_application_launcher.as_ref(),
                ),
                executable,
                registry_directory: Some(registry.directory.clone()),
                build_id: Some(entry.build_id.clone()),
                app_sandbox,
            },
        );
        ensure!(
            replaced.is_none(),
            "user application {identifier:?} would replace an entry the layer does not hide"
        );
    }
    let specs = applications
        .values()
        .map(|application| application.spec.clone())
        .collect::<Vec<_>>();
    validate_application_registry(&specs)
        .context("validate the registry with the user application layer laid over it")?;
    let mut effective_manifest = manifest.clone();
    effective_manifest.applications = specs;
    crate::desktop_protocol::validate_service_relay_launchers(&effective_manifest)?;
    bind_application_launchers(&mut applications)?;
    registry.applications = applications;
    registry.user_layer.laid = laid.laid.clone();
    registry.user_layer.external = laid.external.clone();
    registry.user_layer.withheld = withheld;
    Ok(())
}

pub(super) fn log_set_aside_user_applications(laid: &LaidUserApplications) {
    for (identifier, reason) in &laid.refused {
        warn!(
            event = "user_application_refused",
            application = %identifier,
            reason = %reason,
            "the user application stays installed, and is laid over only a desktop that has no application of its own it would stand in for"
        );
    }
    for (identifier, reason) in &laid.set_aside {
        warn!(
            event = "user_application_set_aside",
            application = %identifier,
            reason = %reason,
            "the user application stays installed and is laid over the next desktop that has room for it"
        );
    }
}

/// Overlays the kept layer onto the startup registry and catalog, copying each executable into the
/// registry directory and probing it at its launch path. Uncopyable or build-ID-mismatched entries
/// are set aside for the session without blocking startup.
pub(super) fn lay_kept_user_applications(
    registry: &mut ApplicationRegistry,
    layer: &mut UserApplicationLayer,
    generation: &RepositoryCatalog,
    manifest: &GenerationManifest,
    session: &ApplicationSession,
) -> RepositoryCatalog {
    if layer.entries.is_empty() {
        return generation.clone();
    }
    let placed = (|| -> Result<()> {
        let store = layer.store()?.to_path_buf();
        let kept = store.join(
            layer
                .executables()
                .context("the kept layer names no executables")?,
        );
        let directory = registry.directory.join(REGISTRY_USER_APPLICATIONS);
        // A directory the registry was already given by an earlier start of
        // the same registry holds nothing a launch has leased yet.
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => {
                fs::remove_dir_all(&directory)?;
            }
            Ok(_) => bail!("{} is not a directory", directory.display()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let directory = create_registry_user_application_directory(&registry.directory)?;
        let mut unusable = Vec::new();
        for (identifier, entry) in &layer.entries {
            let target = directory.join(&entry.application.artifact);
            let copied = copy_active_application(
                &kept.join(&entry.application.artifact),
                &target,
                BundledApplicationOrigin::IndependentSource,
                None,
            )
            .and_then(|()| executable_build_id(&target, identifier, session, None))
            .and_then(|build_id| {
                ensure!(
                    build_id == entry.build_id,
                    "it answers build {build_id:?}, not the {:?} it was installed with",
                    entry.build_id
                );
                Ok(())
            });
            match copied {
                Ok(()) => {
                    registry
                        .user_layer
                        .executables
                        .insert(identifier.clone(), target);
                }
                Err(error) => {
                    let _ = fs::remove_file(&target);
                    error!(
                        event = "user_application_unusable",
                        application = %identifier,
                        error = %format_args!("{error:#}"),
                        "the kept user application is left out of this session"
                    );
                    unusable.push(identifier.clone());
                }
            }
        }
        for identifier in unusable {
            layer.entries.remove(&identifier);
        }
        Ok(())
    })();
    if let Err(error) = placed {
        error!(
            event = "user_application_layer_unusable",
            error = %format_args!("{error:#}"),
            "this session lays no user applications over its desktop"
        );
        registry.user_layer = RegistryUserLayer::default();
        layer.entries.clear();
        return generation.clone();
    }
    // An entry from a repository the person no longer lists keeps its
    // executable beside the others, and is not laid over.
    let listed = listed_user_applications(&layer.entries, &layer.listing);
    let (catalog, laid) = lay_user_applications(generation, &listed, manifest, &layer.listing);
    log_set_aside_user_applications(&laid);
    match apply_laid_user_applications(registry, &layer.entries, &laid, manifest) {
        Ok(()) => {
            info!(
                event = "user_applications_laid_over",
                laid = laid.laid.len(),
                withheld = laid.withheld.len(),
                refused = laid.refused.len(),
                set_aside = laid.set_aside.len()
            );
            catalog
        }
        Err(error) => {
            error!(
                event = "user_application_layer_unusable",
                error = %format_args!("{error:#}"),
                "this session lays no user applications over its desktop"
            );
            generation.clone()
        }
    }
}

/// Staged layer change whose executables and document are already synced to stable storage; commits
/// via one rename, or removes both on drop if uncommitted.
pub(super) struct PreparedUserApplicationVersion {
    store: PathBuf,
    executables: String,
    document: PathBuf,
    committed: bool,
}

impl Drop for PreparedUserApplicationVersion {
    fn drop(&mut self) {
        if !self.committed {
            let _ = fs::remove_file(&self.document);
            let _ = fs::remove_dir_all(self.store.join(&self.executables));
        }
    }
}

impl PreparedUserApplicationVersion {
    /// Atomically renames the staged document inside the compositor's short commit transaction,
    /// then spawns a thread to fsync the store directory before deleting `replaced` executables so
    /// a power loss before the directory flush never leaves the old document dangling.
    pub(super) fn commit(mut self, replaced: Option<String>) -> Result<String> {
        fs::rename(&self.document, self.store.join(USER_APPLICATION_DOCUMENT)).with_context(
            || {
                format!(
                    "make the prepared user application layer the kept one in {}",
                    self.store.display()
                )
            },
        )?;
        self.committed = true;
        let store = self.store.clone();
        let current = self.executables.clone();
        let finished = thread::Builder::new()
            .name("seeddesk-user-applications".to_owned())
            .spawn(move || {
                if let Err(error) = File::open(&store).and_then(|directory| directory.sync_all()) {
                    warn!(
                        event = "user_application_layer_flush_failed",
                        %error,
                        "the changed user application layer may not survive a power loss"
                    );
                    return;
                }
                if let Some(replaced) = replaced.filter(|replaced| *replaced != current) {
                    if let Err(error) = fs::remove_dir_all(store.join(&replaced)) {
                        warn!(
                            event = "user_application_layer_cleanup_failed",
                            %error,
                            "the next start removes the superseded user application executables"
                        );
                    }
                }
            });
        if let Err(error) = finished {
            warn!(
                event = "user_application_layer_flush_failed",
                %error,
                "the changed user application layer may not survive a power loss"
            );
        }
        Ok(self.executables.clone())
    }
}

/// Stages a new layer version using probed snapshots from `installed` and hard-linking unchanged
/// entries from `current`. Syncs every file and the executables directory to stable storage before
/// writing and syncing the staged document.
pub(super) fn prepare_user_application_version(
    store: &Path,
    current: Option<&str>,
    entries: &BTreeMap<String, UserApplicationEntry>,
    installed: &BTreeMap<String, PathBuf>,
    deadline: &OperationDeadline,
) -> Result<PreparedUserApplicationVersion> {
    let executables = format!("{USER_APPLICATION_EXECUTABLES_PREFIX}{}", Uuid::new_v4());
    let document = store.join(format!(
        "{USER_APPLICATION_DOCUMENT_STAGING_PREFIX}{}",
        Uuid::new_v4()
    ));
    let directory = store.join(&executables);
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&directory)
        .with_context(|| {
            format!(
                "create the user application executables {}",
                directory.display()
            )
        })?;
    let prepared = PreparedUserApplicationVersion {
        store: store.to_path_buf(),
        executables,
        document: document.clone(),
        committed: false,
    };
    for (identifier, entry) in entries {
        deadline.check("keep user application executables")?;
        let target = directory.join(&entry.application.artifact);
        if let Some(source) = installed.get(identifier) {
            copy_active_application(
                source,
                &target,
                BundledApplicationOrigin::IndependentSource,
                Some(deadline),
            )?;
            File::open(&target)
                .and_then(|file| file.sync_all())
                .with_context(|| format!("flush user application {identifier:?} to disk"))?;
        } else {
            let current = current.with_context(|| {
                format!("user application {identifier:?} has no kept executable")
            })?;
            fs::hard_link(
                store.join(current).join(&entry.application.artifact),
                &target,
            )
            .with_context(|| format!("keep user application {identifier:?}"))?;
        }
    }
    File::open(&directory)
        .and_then(|handle| handle.sync_all())
        .context("flush the user application executables to disk")?;
    deadline.check("write the user application layer")?;
    let encoded = serde_json::to_vec(&UserApplicationDocument {
        schema: USER_APPLICATION_LAYER_SCHEMA,
        executables: prepared.executables.clone(),
        entries: entries.values().cloned().collect(),
    })
    .context("encode the user application layer")?;
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&document)
        .with_context(|| format!("create {}", document.display()))?;
    file.write_all(&encoded)
        .context("write the user application layer")?;
    file.sync_all()
        .context("flush the user application layer to disk")?;
    Ok(prepared)
}

/// Makes sure the store is a real directory this broker owns, creating it
/// when nothing was ever kept.
fn prepare_user_application_store(store: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(store) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => {
            return Err(error).with_context(|| format!("create {}", store.display()));
        }
    }
    let metadata =
        fs::symlink_metadata(store).with_context(|| format!("inspect {}", store.display()))?;
    // SAFETY: geteuid has no preconditions.
    let broker = unsafe { libc::geteuid() };
    ensure!(
        metadata.is_dir() && !metadata.file_type().is_symlink() && metadata.uid() == broker,
        "{} is not a real directory the broker owns",
        store.display()
    );
    Ok(())
}

fn read_user_application_document(store: &Path) -> Result<Option<UserApplicationDocument>> {
    let path = store.join(USER_APPLICATION_DOCUMENT);
    (|| -> Result<Option<UserApplicationDocument>> {
        let file = match OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .open(&path)
        {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let metadata = file.metadata()?;
        ensure!(
            metadata.is_file() && metadata.len() <= MAX_USER_APPLICATION_DOCUMENT_BYTES,
            "not a regular file of a plausible size"
        );
        let mut encoded = Vec::new();
        file.take(MAX_USER_APPLICATION_DOCUMENT_BYTES + 1)
            .read_to_end(&mut encoded)?;
        let document: UserApplicationDocument = serde_json::from_slice(&encoded)?;
        ensure!(
            document.schema == USER_APPLICATION_LAYER_SCHEMA,
            "schema {} is not {USER_APPLICATION_LAYER_SCHEMA}",
            document.schema
        );
        ensure!(
            user_application_executables_name(&document.executables),
            "it names no executables of its own"
        );
        let mut entries = BTreeMap::new();
        for entry in &document.entries {
            ensure!(
                entries
                    .insert(entry.application.id.clone(), entry.clone())
                    .is_none(),
                "it holds {:?} twice",
                entry.application.id
            );
        }
        validate_user_application_entries(&entries)?;
        Ok(Some(document))
    })()
}

fn user_application_executables_name(name: &str) -> bool {
    name.strip_prefix(USER_APPLICATION_EXECUTABLES_PREFIX)
        .and_then(|identity| Uuid::parse_str(identity).ok().map(|uuid| (identity, uuid)))
        .is_some_and(|(identity, uuid)| uuid.to_string() == identity)
}

/// Removes every version of the layer a store holds beside the kept one:
/// executables a later change superseded, and a change that was still being
/// prepared when its session ended. Anything else is left where it is.
fn remove_unkept_user_application_versions(store: &Path, kept: Option<&str>) {
    let Ok(entries) = fs::read_dir(store) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let removed = if user_application_executables_name(name) && Some(name) != kept {
            fs::remove_dir_all(entry.path())
        } else if name.starts_with(USER_APPLICATION_DOCUMENT_STAGING_PREFIX) {
            fs::remove_file(entry.path())
        } else {
            continue;
        };
        if let Err(error) = removed {
            warn!(
                event = "user_application_layer_cleanup_failed",
                path = %entry.path().display(),
                %error
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop_protocol::repository_app_for_file;

    fn application(id: &str, title: &str) -> RepositoryApplication {
        RepositoryApplication {
            id: id.to_owned(),
            repository: None,
            title: title.to_owned(),
            description: format!("{title} for a test"),
            keywords: Vec::new(),
            locales: Default::default(),
            artifact: format!("app-{id}"),
            icon_png: Vec::new(),
            width: 480,
            height: 360,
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
        }
    }

    fn opening(
        id: &str,
        title: &str,
        types: &[&str],
        extensions: &[&str],
    ) -> RepositoryApplication {
        RepositoryApplication {
            open_path: true,
            open_types: types.iter().map(|value| (*value).to_owned()).collect(),
            open_extensions: extensions.iter().map(|value| (*value).to_owned()).collect(),
            ..application(id, title)
        }
    }

    fn catalog(applications: Vec<RepositoryApplication>) -> RepositoryCatalog {
        RepositoryCatalog {
            schema: REPOSITORY_CATALOG_SCHEMA,
            build_id: "generation-build".to_owned(),
            applications,
        }
    }

    fn layer(applications: Vec<RepositoryApplication>) -> BTreeMap<String, UserApplicationEntry> {
        applications
            .into_iter()
            .map(|application| {
                (
                    application.id.clone(),
                    UserApplicationEntry {
                        build_id: "user-build".to_owned(),
                        build_inputs: Some("a".repeat(64)),
                        application,
                    },
                )
            })
            .collect()
    }

    fn manifest(declared: &str) -> GenerationManifest {
        GenerationManifest {
            contract_key: seeddesk_desktop_contract::current(),
            repository_application_launcher: None,
            service_relay_launcher_artifacts: Vec::new(),
            recovery_arguments: None,
            api_version: DESKTOP_API_VERSION,
            state_schema: DESKTOP_STATE_SCHEMA,
            build_id: "generation-build".to_owned(),
            policy: DesktopPolicy::default(),
            input_interest: InputInterest::default(),
            repository_application_environment: BTreeMap::new(),
            applications: vec![ApplicationSpec {
                launcher: None,
                id: declared.to_owned(),
                source: ApplicationSource::Bundled {
                    artifact: declared.to_owned(),
                },
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::SessionHome,
                environment: BTreeMap::new(),
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            }],
        }
    }

    fn ids(catalog: &RepositoryCatalog) -> Vec<&str> {
        catalog
            .applications
            .iter()
            .map(|application| application.id.as_str())
            .collect()
    }

    fn find<'a>(catalog: &'a RepositoryCatalog, id: &str) -> &'a RepositoryApplication {
        catalog
            .applications
            .iter()
            .find(|application| application.id == id)
            .unwrap_or_else(|| panic!("{id} is in the catalog"))
    }

    fn trust_listing(entries: &[(&str, RepositoryTrust)]) -> RepositoryListing {
        RepositoryListing::Listed(ListedRepositories {
            package_grants: Default::default(),
            desktop_grants: Default::default(),
            repositories: entries
                .iter()
                .map(|(name, trust)| {
                    (
                        (*name).to_owned(),
                        ListedRepository {
                            trust: *trust,
                            approved_commit: None,
                        },
                    )
                })
                .collect(),
            approvals: Some(Default::default()),
        })
    }

    #[test]
    fn a_user_application_takes_file_claims_but_never_the_place_of_a_generation_entry() {
        let generation = catalog(vec![
            opening(
                "picture-viewer",
                "Picture Viewer",
                &["image/png", "image/*"],
                &["pic"],
            ),
            opening("text-editor", "Text Editor", &["text/*"], &["txt"]),
            application("calculator", "Calculator"),
        ]);
        let mut replacement = opening("picture-viewer", "Better Pictures", &["image/webp"], &[]);
        replacement.repository = Some("garden".to_owned());
        let entries = layer(vec![
            replacement,
            opening("drawing", "Drawing", &["image/png"], &["txt"]),
        ]);
        let listing = trust_listing(&[("garden", RepositoryTrust::CoDev)]);
        let (laid_catalog, laid) =
            lay_user_applications(&generation, &entries, &manifest("terminal"), &listing);
        assert_eq!(
            ids(&laid_catalog),
            ["calculator", "drawing", "picture-viewer", "text-editor"],
            "the layer's entries join the catalog in its own order"
        );
        assert_eq!(
            find(&laid_catalog, "picture-viewer").title,
            "Picture Viewer",
            "the generation's own entry keeps its ID"
        );
        assert_eq!(
            find(&laid_catalog, "picture-viewer").open_types,
            ["image/*"],
            "a file type a laid user application claims is no generation entry's any more"
        );
        assert_eq!(
            find(&laid_catalog, "text-editor").open_extensions,
            Vec::<String>::new(),
            "an extension a laid user application claims is no generation entry's any more"
        );
        assert_eq!(find(&laid_catalog, "text-editor").open_types, ["text/*"]);
        assert_eq!(laid.laid, ["drawing"].map(str::to_owned).into());
        assert!(laid.external.is_empty());
        assert!(
            laid.withheld.is_empty(),
            "SeedDesk's own entries are never hidden"
        );
        assert_eq!(
            laid.refused.keys().collect::<Vec<_>>(),
            ["picture-viewer"],
            "{laid:?}"
        );
        assert!(
            laid.refused["picture-viewer"].contains("an app of its own with the same ID"),
            "{laid:?}"
        );
        assert!(laid.set_aside.is_empty());
        validate_repository_catalog(&laid_catalog).expect("the laid catalog is one catalog");
        assert_eq!(
            laid_catalog.build_id, generation.build_id,
            "the catalog still names the generation's build"
        );
    }

    #[test]
    fn external_apps_keep_unclaimed_formats_without_stripping_builtin_or_codev_claims() {
        let generation = catalog(vec![
            opening(
                "text-editor",
                "Text Editor",
                &["text/plain", "text/*"],
                &["txt"],
            ),
            opening("picture-viewer", "Picture Viewer", &["image/png"], &["pic"]),
            application("calculator", "Calculator"),
        ]);

        let mut codev_viewer = opening("my-viewer", "My Viewer", &["image/png"], &["ownfmt"]);
        codev_viewer.repository = Some("own".to_owned());

        let mut external_pad = opening(
            "ext-pad",
            "Ext Pad",
            &["text/plain", "application/x-custom"],
            &["txt", "ownfmt", "customfmt"],
        );
        external_pad.repository = Some("community".to_owned());

        let mut external_overlap_only = opening("ext-plain", "Ext Plain", &["text/*"], &["pic"]);
        external_overlap_only.repository = Some("community".to_owned());

        let entries = layer(vec![
            codev_viewer.clone(),
            external_pad.clone(),
            external_overlap_only,
        ]);
        let external_listing = trust_listing(&[
            ("own", RepositoryTrust::CoDev),
            ("community", RepositoryTrust::External),
        ]);
        let (laid_catalog, laid) = lay_user_applications(
            &generation,
            &entries,
            &manifest("terminal"),
            &external_listing,
        );
        validate_repository_catalog(&laid_catalog).expect("the laid catalog is valid");
        assert_eq!(
            laid.laid,
            ["ext-pad", "ext-plain", "my-viewer"]
                .map(str::to_owned)
                .into()
        );
        assert_eq!(
            laid.external,
            ["ext-pad", "ext-plain"].map(str::to_owned).into()
        );
        assert!(laid.refused.is_empty() && laid.set_aside.is_empty());

        assert_eq!(
            find(&laid_catalog, "text-editor").open_types,
            ["text/plain", "text/*"]
        );
        assert_eq!(find(&laid_catalog, "text-editor").open_extensions, ["txt"]);

        assert!(find(&laid_catalog, "picture-viewer").open_types.is_empty());
        assert_eq!(
            find(&laid_catalog, "picture-viewer").open_extensions,
            ["pic"]
        );
        assert_eq!(find(&laid_catalog, "my-viewer").open_types, ["image/png"]);
        assert_eq!(find(&laid_catalog, "my-viewer").open_extensions, ["ownfmt"]);

        let laid_ext_pad = find(&laid_catalog, "ext-pad");
        assert!(laid_ext_pad.open_path);
        assert_eq!(laid_ext_pad.open_types, ["application/x-custom"]);
        assert!(laid_ext_pad.open_extensions.is_empty());

        // External app whose every claim overlapped built-ins still lays cleanly for Start / Open With.
        let laid_ext_plain = find(&laid_catalog, "ext-plain");
        assert!(laid_ext_plain.open_path);
        assert!(laid_ext_plain.open_types.is_empty());
        assert!(laid_ext_plain.open_extensions.is_empty());

        let mut ext_pad_for_codev = opening(
            "ext-pad",
            "Ext Pad",
            &["text/plain", "application/x-custom"],
            &["txt", "customfmt"],
        );
        ext_pad_for_codev.repository = Some("community".to_owned());
        let single_entries = layer(vec![codev_viewer, ext_pad_for_codev]);
        let codev_listing = trust_listing(&[
            ("own", RepositoryTrust::CoDev),
            ("community", RepositoryTrust::CoDev),
        ]);
        let (codev_catalog, codev_laid) = lay_user_applications(
            &generation,
            &single_entries,
            &manifest("terminal"),
            &codev_listing,
        );
        validate_repository_catalog(&codev_catalog).expect("CoDev laid catalog is valid");
        assert!(codev_laid.external.is_empty());
        assert_eq!(find(&codev_catalog, "text-editor").open_types, ["text/*"]);
        assert!(find(&codev_catalog, "text-editor")
            .open_extensions
            .is_empty());
        assert_eq!(
            find(&codev_catalog, "ext-pad").open_types,
            ["text/plain", "application/x-custom"]
        );
        assert_eq!(
            find(&codev_catalog, "ext-pad").open_extensions,
            ["txt", "customfmt"]
        );
    }

    /// Notepad's file-type declarations (`apps/notepad/seeddesk-app.toml`).
    const NOTEPAD_TYPES: [&str; 12] = [
        "text/*",
        "application/json",
        "application/javascript",
        "application/sql",
        "application/toml",
        "application/xml",
        "application/x-javascript",
        "application/x-shellscript",
        "application/x-yaml",
        "application/yaml",
        "application/*+json",
        "application/*+xml",
    ];
    /// Paint's file-type declarations (`apps/paint/seeddesk-app.toml`).
    const PAINT_TYPES: [&str; 2] = ["image/png", "image/x-png"];

    /// A type a declaration claims: an exact type itself, `k/zz` for a whole
    /// kind, `k/zz+s` for a structured-syntax family.
    fn witness(declaration: &str) -> String {
        let (kind, subtype) = declaration.split_once('/').expect("a type");
        if subtype == "*" {
            format!("{kind}/zz")
        } else if let Some(suffix) = subtype.strip_prefix("*+") {
            format!("{kind}/zz+{suffix}")
        } else {
            declaration.to_owned()
        }
    }

    #[test]
    fn outranking_a_protected_claim_follows_the_catalogs_own_ranking() {
        let declarations = NOTEPAD_TYPES
            .into_iter()
            .chain(PAINT_TYPES)
            .chain([
                "text/plain",
                "text/x-csrc",
                "application/ld+json",
                "image/svg+xml",
                "image/*",
                "image/*+xml",
                "application/*",
                "audio/*",
            ])
            .collect::<Vec<_>>();
        let witnesses = declarations
            .iter()
            .map(|declaration| witness(declaration))
            .collect::<Vec<_>>();
        for protected in &declarations {
            let protecting = opening("protected", "Protected", &[*protected], &[]);
            for declared in &declarations {
                let declaring = opening("declared", "Declared", &[*declared], &[]);
                let expected = declared == protected
                    || witnesses.iter().any(|witness| {
                        protecting
                            .file_claim(witness, None)
                            .is_some_and(|rank| declaring.file_claim(witness, None) > Some(rank))
                    });
                assert_eq!(
                    outranks_a_protected_claim(
                        declared,
                        &BTreeSet::from([(*protected).to_owned()])
                    ),
                    expected,
                    "{declared} beside a protected {protected}"
                );
            }
        }
    }

    #[test]
    fn an_external_app_never_outranks_notepad_or_paint_on_their_files() {
        let generation = catalog(vec![
            opening("notepad", "Notepad", &NOTEPAD_TYPES, &[]),
            opening("paint", "Paint", &PAINT_TYPES, &[]),
        ]);
        let viewer = |repository: &str| {
            let mut viewer = opening(
                "viewer",
                "Viewer",
                &[
                    "text/plain",
                    "text/x-csrc",
                    "application/ld+json",
                    "image/png",
                    "image/*",
                ],
                &["txt", "png", "jpg"],
            );
            viewer.repository = Some(repository.to_owned());
            viewer
        };
        let listing = trust_listing(&[
            ("community", RepositoryTrust::External),
            ("own", RepositoryTrust::CoDev),
        ]);

        let (laid_catalog, laid) = lay_user_applications(
            &generation,
            &layer(vec![viewer("community")]),
            &manifest("terminal"),
            &listing,
        );
        validate_repository_catalog(&laid_catalog).expect("the laid catalog is valid");
        assert_eq!(laid.external, ["viewer"].map(str::to_owned).into());
        let laid_viewer = find(&laid_catalog, "viewer");
        assert_eq!(
            laid_viewer.open_types,
            ["image/*"],
            "only the type no protected claim covers stays"
        );
        assert!(
            laid_viewer.open_extensions.is_empty(),
            "an external app opens files by type only"
        );
        assert_eq!(find(&laid_catalog, "notepad").open_types, NOTEPAD_TYPES);
        assert_eq!(find(&laid_catalog, "paint").open_types, PAINT_TYPES);
        let opener = |mime_type: &str, extension: &str| {
            repository_app_for_file(&laid_catalog.applications, mime_type, Some(extension))
                .map(|application| application.id.as_str())
        };
        assert_eq!(opener("text/plain", "txt"), Some("notepad"));
        assert_eq!(opener("application/ld+json", "jsonld"), Some("notepad"));
        assert_eq!(opener("image/png", "png"), Some("paint"));
        assert_eq!(opener("image/jpeg", "jpg"), Some("viewer"));

        let (codev_catalog, codev_laid) = lay_user_applications(
            &generation,
            &layer(vec![viewer("own")]),
            &manifest("terminal"),
            &listing,
        );
        validate_repository_catalog(&codev_catalog).expect("the co-developed catalog is valid");
        assert!(codev_laid.external.is_empty());
        let codev_viewer = find(&codev_catalog, "viewer");
        assert_eq!(codev_viewer.open_types, viewer("own").open_types);
        assert_eq!(codev_viewer.open_extensions, ["txt", "png", "jpg"]);
        assert_eq!(
            find(&codev_catalog, "paint").open_types,
            ["image/x-png"],
            "a co-developed app takes the type it declares from a built-in"
        );
        assert_eq!(
            repository_app_for_file(&codev_catalog.applications, "image/png", Some("png"))
                .map(|application| application.id.as_str()),
            Some("viewer")
        );
    }

    #[test]
    fn a_user_application_replaces_an_app_a_preview_brought_from_a_repository() {
        let mut previewed = opening("sketchpad", "Sketchpad Preview", &["image/png"], &[]);
        previewed.repository = Some("garden".to_owned());
        let mut titled = application("doodle", "Doodle");
        titled.repository = Some("garden".to_owned());
        let generation = catalog(vec![
            application("calculator", "Calculator"),
            previewed,
            titled,
        ]);
        let mut installed = application("sketchpad", "Sketchpad");
        installed.repository = Some("garden".to_owned());
        let entries = layer(vec![installed, application("my-doodle", "DOODLE")]);
        let listing = trust_listing(&[("garden", RepositoryTrust::CoDev)]);
        let (laid_catalog, laid) =
            lay_user_applications(&generation, &entries, &manifest("terminal"), &listing);
        assert_eq!(ids(&laid_catalog), ["calculator", "my-doodle", "sketchpad"]);
        assert_eq!(
            find(&laid_catalog, "sketchpad"),
            &entries["sketchpad"].application,
            "the installed build takes the previewed one's place"
        );
        assert_eq!(
            laid.laid,
            ["my-doodle", "sketchpad"].map(str::to_owned).into()
        );
        assert_eq!(
            laid.withheld,
            ["doodle", "sketchpad"].map(str::to_owned).into()
        );
        assert!(laid.refused.is_empty(), "{laid:?}");
    }

    #[test]
    fn a_user_application_with_a_generation_entrys_name_in_any_language_is_refused() {
        let mut stopwatch = application("stopwatch", "Stopwatch");
        stopwatch.locales.insert(
            "de".to_owned(),
            crate::desktop_protocol::RepositoryApplicationLocale {
                title: Some("Stoppuhr".to_owned()),
                ..Default::default()
            },
        );
        let generation = catalog(vec![application("calculator", "Calculator"), stopwatch]);
        let mut timer = application("timer", "Timer");
        timer.locales.insert(
            "fr".to_owned(),
            crate::desktop_protocol::RepositoryApplicationLocale {
                title: Some("STOPPUHR".to_owned()),
                ..Default::default()
            },
        );
        let entries = layer(vec![
            application("my-calculator", "CALCULATOR"),
            timer,
            application("abacus", "Abacus"),
        ]);
        let (laid_catalog, laid) = lay_user_applications(
            &generation,
            &entries,
            &manifest("terminal"),
            &RepositoryListing::Unknown,
        );
        assert_eq!(
            ids(&laid_catalog),
            ["abacus", "calculator", "stopwatch"],
            "no two entries a person sees share a name, and SeedDesk's own keep theirs"
        );
        assert_eq!(laid.laid, ["abacus"].map(str::to_owned).into());
        assert_eq!(
            laid.refused["my-calculator"],
            "SeedDesk's own app \u{201c}Calculator\u{201d} has the same name, which an app from elsewhere may not take"
        );
        assert!(
            laid.refused["timer"].contains("\u{201c}Stopwatch\u{201d}"),
            "{laid:?}"
        );
    }

    #[test]
    fn a_user_application_may_not_take_the_name_of_the_desktops_own_programs() {
        let generation = catalog(vec![application("calculator", "Calculator")]);
        let mut shell = application("shell", "Shell");
        shell.locales.insert(
            "de".to_owned(),
            crate::desktop_protocol::RepositoryApplicationLocale {
                title: Some("TERMINAL".to_owned()),
                ..Default::default()
            },
        );
        let entries = layer(vec![
            application("changer", "mutator"),
            shell,
            application("notes", "Notes"),
        ]);
        let (laid_catalog, laid) = lay_user_applications(
            &generation,
            &entries,
            &manifest("terminal"),
            &RepositoryListing::Unknown,
        );
        assert_eq!(ids(&laid_catalog), ["calculator", "notes"]);
        assert_eq!(
            laid.refused["changer"],
            "SeedDesk's own app \u{201c}Mutator\u{201d} has the same name, which an app from elsewhere may not take"
        );
        assert!(
            laid.refused["shell"].contains("\u{201c}Terminal\u{201d}"),
            "{laid:?}"
        );
    }

    #[test]
    fn a_user_application_asking_to_be_left_out_of_the_menus_is_refused() {
        let generation = catalog(vec![application("calculator", "Calculator")]);
        let mut hidden = application("hidden", "Hidden");
        hidden.unlisted = true;
        let entries = layer(vec![hidden, application("notes", "Notes")]);
        let (laid_catalog, laid) = lay_user_applications(
            &generation,
            &entries,
            &manifest("terminal"),
            &RepositoryListing::Unknown,
        );
        assert_eq!(ids(&laid_catalog), ["calculator", "notes"]);
        assert_eq!(laid.laid, ["notes"].map(str::to_owned).into());
        assert!(
            laid.refused["hidden"].contains("left out of Start, search and Open with"),
            "{laid:?}"
        );
    }

    #[test]
    fn user_layer_binds_the_declared_launcher_before_committing_the_overlay() {
        let mut declared = manifest("holder");
        declared.repository_application_launcher =
            Some(crate::desktop_protocol::ApplicationLauncher {
                source: ApplicationSource::Bundled {
                    artifact: "holder".to_owned(),
                },
                arguments: vec!["--".to_owned()],
            });
        declared.service_relay_launcher_artifacts = vec!["holder".to_owned()];
        let entries = layer(vec![application("notes", "Notes")]);
        let (_, laid) = lay_user_applications(
            &catalog(Vec::new()),
            &entries,
            &declared,
            &RepositoryListing::Unknown,
        );
        assert!(laid.set_aside.is_empty());
        assert_eq!(laid.laid, BTreeSet::from(["notes".to_owned()]));

        let candidate = PathBuf::from("/candidate");
        let make_registry = |spec: ApplicationSpec| {
            let id = spec.id.clone();
            ApplicationRegistry {
                applications: BTreeMap::from([(
                    id.clone(),
                    ActiveApplication {
                        launcher_executable: None,
                        launcher_registry_directory: None,
                        cooperation_host_launcher: None,
                        spec,
                        executable: candidate.join(id),
                        registry_directory: Some(candidate.clone()),
                        build_id: Some("generation-build".to_owned()),
                        app_sandbox: None,
                    },
                )]),
                directory: candidate.clone(),
                user_layer: RegistryUserLayer {
                    executables: BTreeMap::from([(
                        "notes".to_owned(),
                        candidate.join("app-notes"),
                    )]),
                    ..RegistryUserLayer::default()
                },
            }
        };
        let mut registry = make_registry(declared.applications[0].clone());
        let launcher_directory = PathBuf::from("/launcher-registry");
        let holder = registry.applications.get_mut("holder").unwrap();
        holder.executable = launcher_directory.join("holder");
        holder.registry_directory = Some(launcher_directory.clone());
        apply_laid_user_applications(&mut registry, &entries, &laid, &declared).unwrap();
        let notes = &registry.applications["notes"];
        assert_eq!(
            notes.spec.source,
            ApplicationSource::Bundled {
                artifact: entries["notes"].application.artifact.clone()
            }
        );
        assert_eq!(
            notes.spec.launcher,
            declared.repository_application_launcher
        );
        assert_eq!(
            notes.launcher_executable,
            Some(launcher_directory.join("holder"))
        );
        assert_eq!(notes.registry_directory, Some(candidate.clone()));
        assert_eq!(
            notes.launcher_registry_directory,
            Some(launcher_directory.clone())
        );
        assert_eq!(registry.user_layer.laid, laid.laid);

        // No retained primary image names the declared holder in this
        // candidate. Refusing it must leave the original registry whole.
        let standing = manifest("standing").applications.remove(0);
        let mut refused = make_registry(standing.clone());
        assert!(apply_laid_user_applications(&mut refused, &entries, &laid, &declared).is_err());
        assert_eq!(
            refused
                .applications
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            ["standing"]
        );
        assert_eq!(refused.applications["standing"].spec, standing);
        assert_eq!(
            refused.applications["standing"].executable,
            candidate.join("standing")
        );
        assert!(refused.applications["standing"]
            .launcher_executable
            .is_none());
        assert!(refused.applications["standing"]
            .launcher_registry_directory
            .is_none());
        assert!(refused.applications["standing"]
            .cooperation_host_launcher
            .is_none());
        assert!(
            refused.user_layer.laid.is_empty()
                && refused.user_layer.external.is_empty()
                && refused.user_layer.withheld.is_empty()
        );
        assert_eq!(
            refused.user_layer.executables,
            BTreeMap::from([("notes".to_owned(), candidate.join("app-notes"))])
        );
    }

    #[test]
    fn laid_user_applications_attach_sandbox_metadata_with_repository_trust_and_capabilities() {
        let mut declared = manifest("holder");
        declared.repository_application_launcher =
            Some(crate::desktop_protocol::ApplicationLauncher {
                source: ApplicationSource::Bundled {
                    artifact: "holder".to_owned(),
                },
                arguments: vec!["--".to_owned()],
            });
        declared.service_relay_launcher_artifacts = vec!["holder".to_owned()];

        let mut ext_app = application("ext-notes", "External Notes");
        ext_app.repository = Some("external-repo".to_owned());
        ext_app.capabilities = crate::desktop_protocol::AppCapabilities {
            midi: true,
            ..Default::default()
        };
        let mut codev_app = application("dev-notes", "CoDev Notes");
        codev_app.repository = Some("codev-repo".to_owned());
        let entries = layer(vec![ext_app, codev_app]);
        let listing = trust_listing(&[
            ("external-repo", RepositoryTrust::External),
            ("codev-repo", RepositoryTrust::CoDev),
        ]);
        let (_, laid) = lay_user_applications(&catalog(Vec::new()), &entries, &declared, &listing);
        assert_eq!(laid.external, BTreeSet::from(["ext-notes".to_owned()]));

        let candidate = PathBuf::from("/candidate");
        let holder = declared.applications.remove(0);
        let mut registry = ApplicationRegistry {
            applications: BTreeMap::from([(
                "holder".to_owned(),
                ActiveApplication {
                    launcher_executable: None,
                    launcher_registry_directory: None,
                    cooperation_host_launcher: None,
                    spec: holder,
                    executable: candidate.join("holder"),
                    registry_directory: Some(candidate.clone()),
                    build_id: Some("generation-build".to_owned()),
                    app_sandbox: None,
                },
            )]),
            directory: candidate.clone(),
            user_layer: RegistryUserLayer {
                executables: BTreeMap::from([
                    ("ext-notes".to_owned(), candidate.join("app-ext-notes")),
                    ("dev-notes".to_owned(), candidate.join("app-dev-notes")),
                ]),
                ..RegistryUserLayer::default()
            },
        };
        apply_laid_user_applications(&mut registry, &entries, &laid, &declared).unwrap();
        let ext_meta = registry.applications["ext-notes"]
            .app_sandbox
            .as_ref()
            .expect("external repository app has sandbox metadata");
        assert_eq!(ext_meta.repository_name, "external-repo");
        assert_eq!(ext_meta.trust, RepositoryTrust::External);
        assert!(ext_meta.capabilities.midi);
        assert_eq!(ext_meta.mode(), application_sandbox::SandboxMode::Confined);

        let dev_meta = registry.applications["dev-notes"]
            .app_sandbox
            .as_ref()
            .expect("codev repository app has sandbox metadata");
        assert_eq!(dev_meta.repository_name, "codev-repo");
        assert_eq!(dev_meta.trust, RepositoryTrust::CoDev);
        assert_eq!(dev_meta.mode(), application_sandbox::SandboxMode::Confined);

        assert!(registry.applications["ext-notes"].is_from_external_repository());
        assert!(!registry.applications["dev-notes"].is_from_external_repository());
        assert!(
            !registry.applications["holder"].is_from_external_repository(),
            "SeedDesk's own programs are no external repository's"
        );
    }

    #[test]
    fn what_the_layer_cannot_reach_is_set_aside_and_never_refuses_the_generation() {
        let generation = catalog(vec![application("calculator", "Calculator")]);
        let entries = layer(vec![
            application("terminal", "My Terminal"),
            application("notes", "Notes"),
        ]);
        let (laid_catalog, laid) = lay_user_applications(
            &generation,
            &entries,
            &manifest("terminal"),
            &RepositoryListing::Unknown,
        );
        assert_eq!(ids(&laid_catalog), ["calculator", "notes"]);
        assert_eq!(laid.laid, ["notes"].map(str::to_owned).into());
        assert!(
            laid.refused["terminal"].contains("a program of its own with the same ID"),
            "{laid:?}"
        );
        assert!(laid.set_aside.is_empty(), "{laid:?}");

        // A generation whose own catalog leaves no room for the layer keeps
        // its catalog whole, and the layer waits for one that does.
        let full = catalog(
            (0..MAX_REPOSITORY_APPLICATIONS)
                .map(|index| application(&format!("app-{index}"), &format!("App {index}")))
                .collect(),
        );
        let (laid_catalog, laid) = lay_user_applications(
            &full,
            &entries,
            &manifest("terminal"),
            &RepositoryListing::Unknown,
        );
        assert_eq!(laid_catalog, full);
        assert!(laid.laid.is_empty() && laid.external.is_empty() && laid.withheld.is_empty());
        assert_eq!(laid.set_aside.keys().collect::<Vec<_>>(), ["notes"]);
        assert_eq!(laid.refused.keys().collect::<Vec<_>>(), ["terminal"]);
        assert!(laid.set_aside["notes"].contains("no room for the whole layer"));
    }

    #[test]
    fn a_layer_is_held_to_what_one_catalog_is_and_names_identifiable_builds() {
        let valid = layer(vec![
            opening("drawing", "Drawing", &["image/png"], &[]),
            opening("viewer", "Viewer", &["image/gif"], &["pic"]),
        ]);
        validate_user_application_entries(&valid).expect("a valid layer");
        validate_user_application_entries(&BTreeMap::new()).expect("an empty layer");

        let mut claimed_twice = valid.clone();
        claimed_twice
            .get_mut("viewer")
            .unwrap()
            .application
            .open_types = vec!["image/png".to_owned()];
        assert!(validate_user_application_entries(&claimed_twice).is_err());

        let mut same_title = valid.clone();
        same_title.get_mut("viewer").unwrap().application.title = "drawing".to_owned();
        assert!(validate_user_application_entries(&same_title).is_err());

        let mut unidentified = valid.clone();
        unidentified.get_mut("viewer").unwrap().build_id = UNIDENTIFIED_BUILD_ID.to_owned();
        assert!(validate_user_application_entries(&unidentified).is_err());

        let mut misfiled = valid.clone();
        let entry = misfiled.remove("viewer").unwrap();
        misfiled.insert("other".to_owned(), entry);
        assert!(validate_user_application_entries(&misfiled).is_err());

        let mut reserved = valid;
        let mut entry = reserved.remove("viewer").unwrap();
        entry.application = application("mutator", "Not The Mutator");
        reserved.insert("mutator".to_owned(), entry);
        assert!(validate_user_application_entries(&reserved).is_err());
    }

    fn standing_in_the_background(id: &str, title: &str) -> RepositoryApplication {
        let mut application = application(id, title);
        application.repository = Some("garden".to_owned());
        application.background = true;
        application
    }

    #[test]
    fn a_repository_apps_background_half_waits_until_its_build_is_confirmed_for_this_seeddesk() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join(USER_APPLICATION_STORE);
        let running = crate::build_id();
        let entries = layer(vec![
            standing_in_the_background("meter", "Meter"),
            standing_in_the_background("watcher", "Watcher"),
            // Neither a window alone nor an entry from no repository waits.
            {
                let mut window = application("drawing", "Drawing");
                window.repository = Some("garden".to_owned());
                window
            },
            {
                let mut own = application("helper", "Helper");
                own.background = true;
                own
            },
        ]);
        let mut opened = UserApplicationLayer::open(store.clone());
        opened.adopt(entries.clone(), None);
        assert!(opened.awaits_current_build("meter"));
        assert!(opened.awaits_current_build("watcher"));
        assert!(!opened.awaits_current_build("drawing"));
        assert!(!opened.awaits_current_build("helper"));
        assert!(!opened.awaits_current_build("absent"));

        assert!(opened
            .confirm_current_builds("another-build", &BTreeMap::new(), &BTreeSet::new())
            .is_err());
        let confirmed = opened
            .confirm_current_builds(
                running,
                &BTreeMap::from([("meter".to_owned(), "b".repeat(64))]),
                &BTreeSet::new(),
            )
            .unwrap();
        assert_eq!(confirmed, ConfirmedBuilds::default());
        assert!(opened.awaits_current_build("meter"));

        let confirmed = opened
            .confirm_current_builds(
                running,
                &BTreeMap::from([("meter".to_owned(), "a".repeat(64))]),
                &BTreeSet::from(["watcher".to_owned()]),
            )
            .unwrap();
        assert_eq!(
            confirmed,
            ConfirmedBuilds {
                started: vec!["meter".to_owned()],
                tell: vec![("watcher".to_owned(), "Watcher".to_owned())],
            }
        );
        assert!(!opened.awaits_current_build("meter"));
        assert!(opened.awaits_current_build("watcher"));
        // The person is told once about a failed rebuild, and a confirmation
        // repeated changes nothing.
        let again = opened
            .confirm_current_builds(
                running,
                &BTreeMap::from([("meter".to_owned(), "a".repeat(64))]),
                &BTreeSet::from(["watcher".to_owned()]),
            )
            .unwrap();
        assert_eq!(again, ConfirmedBuilds::default());

        let mut reopened = UserApplicationLayer::open(store.clone());
        reopened.adopt(entries.clone(), None);
        assert!(!reopened.awaits_current_build("meter"));
        assert!(reopened.awaits_current_build("watcher"));
        assert_eq!(
            reopened
                .confirm_current_builds(
                    running,
                    &BTreeMap::new(),
                    &BTreeSet::from(["watcher".to_owned()])
                )
                .unwrap(),
            ConfirmedBuilds::default(),
            "a restart of the same build does not tell the person again"
        );

        let mut record: CurrentBuilds =
            serde_json::from_slice(&fs::read(store.join(USER_APPLICATION_CURRENT_BUILDS)).unwrap())
                .unwrap();
        record.seeddesk = "an-earlier-build".to_owned();
        write_current_builds(&store, &record).unwrap();
        let mut moved_on = UserApplicationLayer::open(store.clone());
        moved_on.adopt(entries.clone(), None);
        assert!(moved_on.awaits_current_build("meter"));
        assert!(moved_on.awaits_current_build("watcher"));
        assert_eq!(
            moved_on
                .confirm_current_builds(
                    running,
                    &BTreeMap::new(),
                    &BTreeSet::from(["watcher".to_owned()])
                )
                .unwrap()
                .tell,
            [("watcher".to_owned(), "Watcher".to_owned())],
            "a failure for a new build is told again"
        );

        let mut rebuilt = entries;
        rebuilt.get_mut("meter").unwrap().build_inputs = Some("c".repeat(64));
        reopened.adopt(rebuilt, None);
        assert!(reopened.awaits_current_build("meter"));
    }

    #[test]
    fn an_unreadable_record_of_current_builds_confirms_nothing_and_is_replaced() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join(USER_APPLICATION_STORE);
        let entries = layer(vec![standing_in_the_background("meter", "Meter")]);
        drop(UserApplicationLayer::open(store.clone()));
        seeddesk_atomic_file::write(store.join(USER_APPLICATION_CURRENT_BUILDS), b"{ not json")
            .unwrap();
        let mut opened = UserApplicationLayer::open(store.clone());
        opened.adopt(entries, None);
        assert!(opened.awaits_current_build("meter"));
        opened
            .confirm_current_builds(
                crate::build_id(),
                &BTreeMap::from([("meter".to_owned(), "a".repeat(64))]),
                &BTreeSet::new(),
            )
            .unwrap();
        assert!(!opened.awaits_current_build("meter"));
        assert!(serde_json::from_slice::<CurrentBuilds>(
            &fs::read(store.join(USER_APPLICATION_CURRENT_BUILDS)).unwrap()
        )
        .is_ok());
    }

    #[test]
    fn a_kept_layer_survives_reopening_and_its_store_keeps_only_the_named_version() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join(USER_APPLICATION_STORE);
        let opened = UserApplicationLayer::open(store.clone());
        assert!(opened.entries.is_empty() && opened.store().is_ok());

        let source = directory.path().join("drawing");
        seeddesk_atomic_file::write(&source, b"#!/bin/sh\necho drawing\n").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o755)).unwrap();
        let entries = layer(vec![application("drawing", "Drawing")]);
        let deadline = OperationDeadline::after(Duration::from_secs(600), "a kept layer test");
        let first = prepare_user_application_version(
            &store,
            None,
            &entries,
            &BTreeMap::from([("drawing".to_owned(), source)]),
            &deadline,
        )
        .unwrap();
        let first = first.commit(None).unwrap();

        let mut grown = entries.clone();
        grown.extend(layer(vec![application("notes", "Notes")]));
        let notes = directory.path().join("notes");
        seeddesk_atomic_file::write(&notes, b"#!/bin/sh\necho notes\n").unwrap();
        fs::set_permissions(&notes, fs::Permissions::from_mode(0o755)).unwrap();
        let second = prepare_user_application_version(
            &store,
            Some(&first),
            &grown,
            &BTreeMap::from([("notes".to_owned(), notes)]),
            &deadline,
        )
        .unwrap();
        let abandoned = prepare_user_application_version(
            &store,
            Some(&first),
            &entries,
            &BTreeMap::new(),
            &deadline,
        )
        .unwrap();
        let second = second.commit(Some(first.clone())).unwrap();
        std::mem::forget(abandoned);

        let reopened = UserApplicationLayer::open(store.clone());
        assert_eq!(reopened.entries, grown);
        assert_eq!(reopened.executables(), Some(second.as_str()));
        assert_eq!(
            fs::read(store.join(&second).join("app-drawing")).unwrap(),
            b"#!/bin/sh\necho drawing\n"
        );
        let mut left = fs::read_dir(&store)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect::<Vec<_>>();
        left.sort();
        let mut kept = vec![USER_APPLICATION_DOCUMENT.to_owned(), second];
        kept.sort();
        assert_eq!(
            left, kept,
            "a start keeps only the version its document names"
        );
    }

    #[test]
    fn unreadable_layers_preserve_their_document_and_every_payload_on_reopening() {
        for case in ["malformed", "schema", "entries", "nonregular"] {
            let directory = tempfile::tempdir().unwrap();
            let store = directory.path().join(USER_APPLICATION_STORE);
            fs::create_dir(&store).unwrap();
            let named = format!("{USER_APPLICATION_EXECUTABLES_PREFIX}{}", Uuid::new_v4());
            fs::create_dir(store.join(&named)).unwrap();
            let payload = store.join(&named).join("app-drawing");
            seeddesk_atomic_file::write(&payload, b"retained executable").unwrap();
            let path = store.join(USER_APPLICATION_DOCUMENT);
            let mut document = serde_json::to_value(UserApplicationDocument {
                schema: USER_APPLICATION_LAYER_SCHEMA,
                executables: named.clone(),
                entries: layer(vec![application("drawing", "Drawing")])
                    .into_values()
                    .collect(),
            })
            .unwrap();
            let original = match case {
                "malformed" => b"{broken".to_vec(),
                "schema" => {
                    document["schema"] = serde_json::json!(99);
                    serde_json::to_vec(&document).unwrap()
                }
                "entries" => {
                    document["entries"][0]["build_id"] = serde_json::json!(UNIDENTIFIED_BUILD_ID);
                    serde_json::to_vec(&document).unwrap()
                }
                "nonregular" => {
                    fs::create_dir(&path).unwrap();
                    Vec::new()
                }
                _ => unreachable!(),
            };
            if case != "nonregular" {
                seeddesk_atomic_file::write(&path, &original).unwrap();
            }
            for _ in 0..2 {
                let unreadable = UserApplicationLayer::open(store.clone());
                assert!(unreadable.entries.is_empty(), "{case}");
                assert!(
                    format!("{:#}", unreadable.store().unwrap_err()).contains("left unchanged"),
                    "{case}"
                );
                assert_eq!(
                    fs::read(&payload).unwrap(),
                    b"retained executable",
                    "{case}"
                );
                if case == "nonregular" {
                    assert!(path.is_dir());
                } else {
                    assert_eq!(fs::read(&path).unwrap(), original, "{case}");
                }
                assert_eq!(
                    fs::read_dir(&store).unwrap().count(),
                    2,
                    "{case}: no prepared replacement"
                );
            }
        }
    }

    #[test]
    fn missing_and_supported_empty_documents_admit_first_installation() {
        let directory = tempfile::tempdir().unwrap();
        let store = directory.path().join(USER_APPLICATION_STORE);
        assert!(UserApplicationLayer::open(store.clone()).store().is_ok());
        let named = format!("{USER_APPLICATION_EXECUTABLES_PREFIX}{}", Uuid::new_v4());
        fs::create_dir(store.join(&named)).unwrap();
        seeddesk_atomic_file::write(
            store.join(USER_APPLICATION_DOCUMENT),
            serde_json::to_vec(&UserApplicationDocument {
                schema: USER_APPLICATION_LAYER_SCHEMA,
                executables: named,
                entries: Vec::new(),
            })
            .unwrap(),
        )
        .unwrap();
        assert!(UserApplicationLayer::open(store).store().is_ok());
    }

    #[test]
    fn an_unusable_store_refuses_changes_without_following_its_link() {
        let directory = tempfile::tempdir().unwrap();
        let elsewhere = directory.path().join("elsewhere");
        fs::create_dir(&elsewhere).unwrap();
        let linked = directory.path().join("linked");
        std::os::unix::fs::symlink(&elsewhere, &linked).unwrap();
        let refused = UserApplicationLayer::open(linked);
        assert!(refused.entries.is_empty());
        assert!(format!("{:#}", refused.store().unwrap_err()).contains("left unchanged"));
        assert_eq!(fs::read_dir(elsewhere).unwrap().count(), 0);
    }
}

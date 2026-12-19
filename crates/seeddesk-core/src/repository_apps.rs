//! What a repository-native application is, asked once.
//!
//! Two questions have to be answered the same way everywhere they come up:
//! which identifiers name an application below `apps/`, and which preview a
//! committed range may be offered. Copies of a classification rule are only
//! ever as good as the last edit that remembered all of them, so each is
//! answered here once.
//!
//! The identifier rule is compiled in because two of its callers cannot do
//! anything else: the compositor validates registry IDs while a session is
//! running, and the controller validates them while it swaps a registry, and
//! neither can start an interpreter to ask.
//!
//! The preview path rule is [`classify_preview`]. The Mutator's build broker
//! and the merge manager both ask it about the exact commit they gate, and it
//! decides what an accepted gate hands over — nothing, the changed
//! applications' payloads, or one complete generation — never which Test Jobs
//! the gate runs: every file's `tjm.json` answers that.
//!
//! [`GateScope`] and [`GateSelection`] remain as the shape of the records an
//! accepted gate leaves behind — build receipts, the canonical build store,
//! the artifact handoff — and of records older builds wrote while a gate was
//! still chosen by route. A gate today records only [`GateScope::Full`] or
//! [`GateScope::Apps`], through [`PreviewScope::gate_selection`]; the other
//! variants exist so that those older records still read.

use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

/// The literal, case-sensitive suffix of a documentation path: a range whose
/// every changed path ends in it offers Merge documentation.
pub const MARKDOWN_SUFFIX: &str = ".md";

/// Changed-app metadata handed over by an accepted gate for registry previews; full-generation and
/// diagnostic builds write elsewhere so they cannot overwrite this accepted delta.
pub const APP_PREVIEW_CATALOG_RELATIVE: &str =
    "target/seeddesk-app-preview-catalog/seeddesk-app-catalog/catalog.json";

/// Same gate's changed apps as one <build>.json catalog per build (SeedDesk vs. asset-repo
/// commits), synced with scripts/app_catalog.py (PREVIEW_BUILD_CATALOGS).
pub const THEME_PREVIEW_RELATIVE: &str = "target/seeddesk-theme-preview.json";

pub const APP_PREVIEW_BUILD_CATALOGS_RELATIVE: &str = "target/seeddesk-app-preview-catalog/builds";

/// Root-relative directory holding one app-ID-named directory per repository app; synced with
/// scripts/app_location.py as the single source of truth.
pub const APPS_DIRECTORY: &str = "apps";

pub fn applications_directory(checkout: &Path) -> PathBuf {
    checkout.join(APPS_DIRECTORY)
}

/// Virtual prefix (app-repositories/<name>/<path>) linking asset repos beside a checkout for job
/// keying and classification; synced with scripts/app_location.py and never discovered by listing.
pub const REPOSITORIES_DIRECTORY: &str = "app-repositories";

/// Returns (app_dir, subpath) for paths under APPS_DIRECTORY or top-level asset-repo dirs under
/// REPOSITORIES_DIRECTORY. Returns the identifier unvalidated; check validity via
/// valid_repository_app_id.
pub fn application_of(path: &str) -> Option<(&str, &str)> {
    let rest = match path
        .strip_prefix(APPS_DIRECTORY)
        .and_then(|rest| rest.strip_prefix('/'))
    {
        Some(rest) => rest,
        None => repository_of(path)?.1,
    };
    let (identifier, below) = rest.split_once('/')?;
    (!identifier.is_empty()).then_some((identifier, below))
}

pub fn repository_of(path: &str) -> Option<(&str, &str)> {
    let rest = path
        .strip_prefix(REPOSITORIES_DIRECTORY)?
        .strip_prefix('/')?;
    let (name, below) = rest.split_once('/')?;
    (!name.is_empty() && !below.is_empty()).then_some((name, below))
}

/// Trusted-host-named asset repository mapped under REPOSITORIES_DIRECTORY; checkout must be the
/// range's head, whose top-level APP_MANIFEST directories define its apps.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetRepositoryCheckout {
    pub name: String,
    pub checkout: PathBuf,
}

/// The file that makes a directory an application.
pub const APP_MANIFEST: &str = "seeddesk-app.toml";

const MAX_APP_ID_BYTES: usize = 48;
/// The identities SeedDesk's own two replaceable processes report frame
/// stalls under, on the wire every catalog application reports on too.
const RESERVED_APP_IDS: [&str; 2] = ["desktop", "mutator"];

pub const TERMINAL_TITLE: &str = "Terminal";
pub const MUTATOR_TITLE: &str = "Mutator";
/// Start titles reserved for SeedDesk's own programs (case-insensitive across languages); apps are
/// barred from taking them here and in scripts/app_catalog.py.
pub const OWN_PROGRAM_TITLES: [&str; 2] = [TERMINAL_TITLE, MUTATOR_TITLE];

#[must_use]
pub fn own_program_title(title: &str) -> Option<&'static str> {
    let folded = title.to_lowercase();
    OWN_PROGRAM_TITLES
        .into_iter()
        .find(|own| own.to_lowercase() == folded)
}

/// Validates repository app IDs (<= MAX_APP_ID_BYTES lowercase ASCII/digits with single hyphens,
/// excluding RESERVED_APP_IDS); synced with scripts/app_catalog.py so gate and session agree.
pub fn valid_repository_app_id(identifier: &str) -> bool {
    !identifier.is_empty()
        && !RESERVED_APP_IDS.contains(&identifier)
        && identifier.len() <= MAX_APP_ID_BYTES
        && identifier.split('-').all(|word| {
            !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        })
}

/// Cap (64) on apps per gate scope/preview across persisted build proofs; changes under
/// crates/apps/ name every catalogued app and fail classification rather than silently omitting
/// apps if exceeded.
pub const MAX_GATE_SCOPE_APPLICATIONS: usize = 64;

#[must_use]
pub fn is_markdown_path(path: &str) -> bool {
    path.ends_with(MARKDOWN_SUFFIX)
}

/// Max apps named in a single-line preview label before summarizing the remaining count; the full
/// list belongs in gate output.
const LABELLED_APPLICATIONS: usize = 3;

/// Accepted gate output recorded in receipts and the canonical build store (only Full and Apps are
/// produced now; retired variants remain for decoding old full-generation records). App IDs are
/// valid, sorted, deduplicated, and <= MAX_GATE_SCOPE_APPLICATIONS.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "route", rename_all = "snake_case", deny_unknown_fields)]
pub enum GateScope {
    /// One complete generation: what every range outside a registry preview
    /// leaves behind, and what a canonical publication always records.
    Full,
    /// Only the named applications' payloads: a registry preview.
    Apps {
        application_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        theme_references: Vec<String>,
    },
    /// Recorded by the retired desktop-generation route, optionally with the
    /// application gates that composed into it.
    Desktop { application_ids: Vec<String> },
    /// Recorded by the retired Mutator route.
    Mutator,
    /// Recorded by the retired Mutator route composed with application gates.
    MutatorApps { application_ids: Vec<String> },
    /// Recorded by the retired composition of the desktop and Mutator routes,
    /// optionally with application gates.
    DesktopMutator { application_ids: Vec<String> },
}

/// Accepted gate outcome including NoGate (documentation-only range that runs named jobs but hands
/// over no build, inheriting the prior runtime). Kept outside GateScope so receipts never pretend a
/// build happened.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "selection", content = "scope", rename_all = "snake_case")]
pub enum GateSelection {
    NoGate,
    Gate(GateScope),
}

/// A qualified repository theme reference, bounded without depending on UI.
pub fn valid_theme_reference(reference: &str) -> bool {
    let Some((repository, id)) = reference
        .strip_prefix("repository:")
        .and_then(|rest| rest.split_once(':'))
    else {
        return false;
    };
    reference.len() <= 192
        && repository.len() <= 64
        && repository != "seeddesk"
        && repository
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && repository
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b))
        && id.len() <= 64
        && id.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn validate_theme_references(references: &[String]) -> Result<()> {
    ensure!(
        references.len() <= 128
            && references.windows(2).all(|pair| pair[0] < pair[1])
            && references
                .iter()
                .all(|reference| valid_theme_reference(reference)),
        "invalid theme preview references"
    );
    Ok(())
}

impl GateSelection {
    #[must_use]
    pub fn gate_scope(&self) -> Option<&GateScope> {
        match self {
            Self::NoGate => None,
            Self::Gate(scope) => Some(scope),
        }
    }

    #[must_use]
    pub fn into_gate_scope(self) -> Option<GateScope> {
        match self {
            Self::NoGate => None,
            Self::Gate(scope) => Some(scope),
        }
    }

    #[must_use]
    pub fn is_no_gate(&self) -> bool {
        matches!(self, Self::NoGate)
    }
}

impl GateScope {
    /// Canonicalizes app IDs (sorted, deduplicated) here so independent classifications compare
    /// equal and bind retained build proofs to their revision.
    pub fn apps(identifiers: impl IntoIterator<Item = String>) -> Result<Self> {
        let application_ids = Self::canonical_application_ids(identifiers);
        let scope = Self::Apps {
            application_ids,
            theme_references: Vec::new(),
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn assets(
        apps: impl IntoIterator<Item = String>,
        themes: impl IntoIterator<Item = String>,
    ) -> Result<Self> {
        let scope = Self::Apps {
            application_ids: Self::canonical_application_ids(apps),
            theme_references: Self::canonical_application_ids(themes),
        };
        scope.validate()?;
        Ok(scope)
    }

    /// One scope the retired desktop-generation route recorded, in its
    /// canonical form; the canonical build store decodes one with this.
    pub fn desktop(identifiers: impl IntoIterator<Item = String>) -> Result<Self> {
        let application_ids = Self::canonical_application_ids(identifiers);
        let scope = Self::Desktop { application_ids };
        scope.validate()?;
        Ok(scope)
    }

    pub fn mutator_apps(identifiers: impl IntoIterator<Item = String>) -> Result<Self> {
        let scope = Self::MutatorApps {
            application_ids: Self::canonical_application_ids(identifiers),
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn desktop_mutator(identifiers: impl IntoIterator<Item = String>) -> Result<Self> {
        let scope = Self::DesktopMutator {
            application_ids: Self::canonical_application_ids(identifiers),
        };
        scope.validate()?;
        Ok(scope)
    }

    fn canonical_application_ids(identifiers: impl IntoIterator<Item = String>) -> Vec<String> {
        let mut application_ids = identifiers.into_iter().collect::<Vec<_>>();
        application_ids.sort_unstable();
        application_ids.dedup();
        application_ids
    }

    /// Verifies wire/persisted scopes beyond serde shape (non-empty Apps, canonical order, valid
    /// IDs within bound) so readers fail safe rather than showing invalid records.
    pub fn validate(&self) -> Result<()> {
        let (application_ids, may_be_empty) = match self {
            Self::Apps {
                application_ids,
                theme_references,
            } => {
                validate_theme_references(theme_references)?;
                (application_ids, !theme_references.is_empty())
            }
            Self::MutatorApps { application_ids } => (application_ids, false),
            Self::Desktop { application_ids } | Self::DesktopMutator { application_ids } => {
                (application_ids, true)
            }
            Self::Full | Self::Mutator => return Ok(()),
        };
        ensure!(
            may_be_empty || !application_ids.is_empty(),
            "an Apps gate scope names no application"
        );
        ensure!(
            application_ids.len() <= MAX_GATE_SCOPE_APPLICATIONS,
            "an app-bearing gate scope names more than {MAX_GATE_SCOPE_APPLICATIONS} applications"
        );
        ensure!(
            application_ids.windows(2).all(|pair| pair[0] < pair[1]),
            "an app-bearing gate scope is not sorted without repetition"
        );
        if let Some(invalid) = application_ids
            .iter()
            .find(|identifier| !valid_repository_app_id(identifier))
        {
            bail!("an app-bearing gate scope names invalid application {invalid:?}");
        }
        Ok(())
    }

    #[must_use]
    pub fn application_ids(&self) -> &[String] {
        match self {
            Self::Apps {
                application_ids, ..
            }
            | Self::Desktop { application_ids }
            | Self::MutatorApps { application_ids }
            | Self::DesktopMutator { application_ids } => application_ids,
            Self::Full | Self::Mutator => &[],
        }
    }

    #[must_use]
    pub fn is_apps(&self) -> bool {
        matches!(self, Self::Apps { .. })
    }
}

fn application_label(application_ids: &[String]) -> String {
    let named = application_ids
        .iter()
        .take(LABELLED_APPLICATIONS)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    match application_ids.len().saturating_sub(LABELLED_APPLICATIONS) {
        0 => named,
        rest => format!("{named} and {rest} more"),
    }
}

/// The prefix of the crates that exist only for repository applications. A
/// change below it reaches every application and nothing else.
pub const APPS_COMMONS_PREFIX: &str = "crates/apps/";

/// Preview path rule (distinct from Test Jobs run and preview_closure.rs stable-boundary checks):
/// .md-only -> Documentation, apps/<id>/ or crates/apps/ -> Registry, else -> Bundle. Build broker
/// and merge manager both call classify_preview and dictate the gate handoff.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "preview", rename_all = "snake_case", deny_unknown_fields)]
pub enum PreviewScope {
    /// Every changed path is Markdown no standing program embeds: the accepted
    /// commit is merged as documentation, and the runtime it would run is the one it inherited.
    Documentation,
    /// Only repository applications changed: Try installs the named
    /// applications' payloads into the running registry.
    Registry {
        application_ids: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        theme_references: Vec<String>,
    },
    /// Anything else: Try publishes and activates one complete generation.
    Bundle,
}

impl PreviewScope {
    pub fn registry(identifiers: impl IntoIterator<Item = String>) -> Result<Self> {
        let scope = Self::Registry {
            application_ids: GateScope::canonical_application_ids(identifiers),
            theme_references: Vec::new(),
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn assets(
        apps: impl IntoIterator<Item = String>,
        themes: impl IntoIterator<Item = String>,
    ) -> Result<Self> {
        let scope = Self::Registry {
            application_ids: GateScope::canonical_application_ids(apps),
            theme_references: GateScope::canonical_application_ids(themes),
        };
        scope.validate()?;
        Ok(scope)
    }

    pub fn theme_references(&self) -> &[String] {
        match self {
            Self::Registry {
                theme_references, ..
            } => theme_references,
            _ => &[],
        }
    }

    pub fn validate(&self) -> Result<()> {
        let Self::Registry {
            application_ids,
            theme_references,
        } = self
        else {
            return Ok(());
        };
        validate_theme_references(theme_references)?;
        ensure!(
            !application_ids.is_empty() || !theme_references.is_empty(),
            "a registry preview names no asset"
        );
        ensure!(
            application_ids.len() <= MAX_GATE_SCOPE_APPLICATIONS,
            "a registry preview names more than {MAX_GATE_SCOPE_APPLICATIONS} applications"
        );
        ensure!(
            application_ids.windows(2).all(|pair| pair[0] < pair[1]),
            "a registry preview is not sorted without repetition"
        );
        if let Some(invalid) = application_ids
            .iter()
            .find(|identifier| !valid_repository_app_id(identifier))
        {
            bail!("a registry preview names invalid application {invalid:?}");
        }
        Ok(())
    }

    #[must_use]
    pub fn application_ids(&self) -> &[String] {
        match self {
            Self::Registry {
                application_ids, ..
            } => application_ids,
            Self::Documentation | Self::Bundle => &[],
        }
    }

    #[must_use]
    pub fn is_registry(&self) -> bool {
        matches!(self, Self::Registry { .. })
    }

    /// Compares preview variants ignoring app IDs: advancing a base branch along a chat's history
    /// can drop an app from the diff without changing what the accepted gate handed over.
    #[must_use]
    pub fn same_kind(&self, other: &Self) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }

    #[must_use]
    pub fn is_documentation(&self) -> bool {
        matches!(self, Self::Documentation)
    }

    /// Promotes to Bundle when standing or installed programs change, since they may embed changed
    /// .md or app files that the path rule alone cannot detect.
    #[must_use]
    pub fn unless_standing_programs_change(self, standing_programs_change: bool) -> Self {
        if standing_programs_change {
            Self::Bundle
        } else {
            self
        }
    }

    #[must_use]
    pub fn builds_a_generation(&self) -> bool {
        matches!(self, Self::Bundle)
    }

    /// Handoff value passed to scripts/test-all.sh via GATE_HAND_OVER_ENV ("none", named app
    /// payloads/catalogs, or full runtime).
    #[must_use]
    pub fn hand_over(&self) -> String {
        match self {
            Self::Documentation => "none".to_owned(),
            Self::Registry {
                application_ids, ..
            } => std::iter::once("apps")
                .chain(application_ids.iter().map(String::as_str))
                .collect::<Vec<_>>()
                .join(" "),
            Self::Bundle => "runtime".to_owned(),
        }
    }

    /// Landings hand over a full runtime (except Documentation) so the installed build carries the
    /// landed commit's identity.
    #[must_use]
    pub fn landing_hand_over(&self) -> &'static str {
        match self {
            Self::Documentation => "none",
            Self::Registry {
                application_ids,
                theme_references,
            } if application_ids.is_empty() && !theme_references.is_empty() => "apps",
            Self::Registry { .. } | Self::Bundle => "runtime",
        }
    }

    /// Maps any GateSelection receipt (including retired route variants) back to its PreviewScope;
    /// all scopes except Apps and NoGate map to Bundle.
    #[must_use]
    pub fn of_gate_selection(selection: &GateSelection) -> Self {
        match selection {
            GateSelection::NoGate => Self::Documentation,
            GateSelection::Gate(GateScope::Apps {
                application_ids,
                theme_references,
            }) => Self::Registry {
                application_ids: application_ids.clone(),
                theme_references: theme_references.clone(),
            },
            GateSelection::Gate(_) => Self::Bundle,
        }
    }

    pub fn gate_selection(&self) -> Result<GateSelection> {
        Ok(match self {
            Self::Documentation => GateSelection::NoGate,
            Self::Registry {
                application_ids,
                theme_references,
            } => GateSelection::Gate(GateScope::assets(
                application_ids.iter().cloned(),
                theme_references.iter().cloned(),
            )?),
            Self::Bundle => GateSelection::Gate(GateScope::Full),
        })
    }

    #[must_use]
    pub fn label(&self) -> String {
        match self {
            Self::Documentation => "Documentation".to_owned(),
            Self::Registry {
                application_ids,
                theme_references,
            } => {
                if !theme_references.is_empty() {
                    return format!(
                        "Assets: {} apps, {} themes",
                        application_ids.len(),
                        theme_references.len()
                    );
                }
                format!("Apps: {}", application_label(application_ids))
            }
            Self::Bundle => "Complete generation".to_owned(),
        }
    }
}

/// Classifies changed paths using the range-head worktree so added apps are included under
/// crates/apps/ changes; removed apps keep IDs from their paths, and an empty diff conservatively
/// returns Bundle.
pub fn classify_preview(worktree: &Path, changed_paths: &[String]) -> Result<PreviewScope> {
    classify_preview_with_repositories(worktree, &[], changed_paths)
}

/// Extends classify_preview across trusted-host asset repos under REPOSITORIES_DIRECTORY: top-level
/// repo changes preview all apps in that repo, moved apps keep one ID, and unlisted repos fall back
/// to Bundle.
pub fn classify_preview_with_repositories(
    worktree: &Path,
    repositories: &[AssetRepositoryCheckout],
    changed_paths: &[String],
) -> Result<PreviewScope> {
    if changed_paths.is_empty() {
        return Ok(PreviewScope::Bundle);
    }
    let mut applications = std::collections::BTreeSet::new();
    let mut themes = std::collections::BTreeSet::new();
    let mut whole_repositories = std::collections::BTreeSet::new();
    let mut commons = false;
    let mut documentation = true;
    for path in changed_paths.iter().filter(|path| !is_markdown_path(path)) {
        documentation = false;
        if path.starts_with(APPS_COMMONS_PREFIX) {
            commons = true;
            continue;
        }
        if let Some((name, inside)) = repository_of(path) {
            let Some(repository) = repositories
                .iter()
                .find(|repository| repository.name == name)
            else {
                return Ok(PreviewScope::Bundle);
            };
            if let Some((id, _)) = inside.split_once('/') {
                let manifest = format!("{REPOSITORIES_DIRECTORY}/{name}/{id}/seeddesk-asset.toml");
                if repository
                    .checkout
                    .join(id)
                    .join("seeddesk-asset.toml")
                    .is_file()
                    || changed_paths.contains(&manifest)
                {
                    let reference = format!("repository:{name}:{id}");
                    ensure!(
                        valid_theme_reference(&reference),
                        "invalid repository theme identifier"
                    );
                    themes.insert(reference);
                    if valid_repository_app_id(id)
                        && (repository.checkout.join(id).join(APP_MANIFEST).is_file()
                            || inside.ends_with(APP_MANIFEST))
                    {
                        applications.insert(id.to_owned());
                    }
                    continue;
                }
            }
            // Missing at head means the range removed that directory; classify it as that app
            // rather than repo-wide.
            let directory = inside.split_once('/').map(|(directory, _)| directory);
            let held = directory.is_some_and(|directory| {
                let at_head = repository.checkout.join(directory);
                at_head.join(APP_MANIFEST).is_file() || !at_head.exists()
            });
            match application_of(path) {
                Some((identifier, rest))
                    if held && valid_repository_app_id(identifier) && !rest.is_empty() =>
                {
                    applications.insert(identifier.to_owned());
                }
                _ => {
                    whole_repositories.insert(repository.checkout.clone());
                }
            }
            continue;
        }
        let application = match application_of(path) {
            Some((identifier, rest)) if valid_repository_app_id(identifier) && !rest.is_empty() => {
                identifier
            }
            _ => return Ok(PreviewScope::Bundle),
        };
        applications.insert(application.to_owned());
    }
    if documentation {
        return Ok(PreviewScope::Documentation);
    }
    if commons {
        applications.extend(catalogued_application_ids(worktree)?);
        whole_repositories.extend(
            repositories
                .iter()
                .map(|repository| repository.checkout.clone()),
        );
    }
    for checkout in &whole_repositories {
        applications.extend(repository_application_ids(checkout)?);
        let name = &repositories
            .iter()
            .find(|repository| &repository.checkout == checkout)
            .context("repository checkout lost its name")?
            .name;
        for id in repository_theme_ids(checkout)? {
            themes.insert(format!("repository:{name}:{id}"));
        }
    }
    if applications.is_empty() && themes.is_empty() {
        return Ok(PreviewScope::Bundle);
    }
    PreviewScope::assets(applications, themes)
}

/// Theme package names declared by a repository; content validation is UI-owned.
pub fn repository_theme_ids(checkout: &Path) -> Result<Vec<String>> {
    let mut ids = Vec::new();
    for entry in std::fs::read_dir(checkout)? {
        let entry = entry?;
        if entry.file_name().as_encoded_bytes().starts_with(b".")
            || !entry.path().join("seeddesk-asset.toml").is_file()
        {
            continue;
        }
        ensure!(
            entry.file_type()?.is_dir(),
            "theme package must be a real directory"
        );
        let id = entry
            .file_name()
            .into_string()
            .map_err(|_| anyhow::anyhow!("theme package has a non-UTF8 name"))?;
        ensure!(
            valid_theme_reference(&format!("repository:fixture:{id}")),
            "invalid theme package name"
        );
        ids.push(id);
        ensure!(ids.len() <= 128, "too many repository themes");
    }
    ids.sort_unstable();
    Ok(ids)
}

/// Lists non-hidden top-level directories containing APP_MANIFEST in an asset repo; refuses
/// symlinks or invalid app IDs instead of guessing.
pub fn repository_application_ids(checkout: &Path) -> Result<Vec<String>> {
    let entries = std::fs::read_dir(checkout)
        .with_context(|| format!("list the asset repository {}", checkout.display()))?;
    let mut identifiers = Vec::new();
    for entry in entries {
        let entry =
            entry.with_context(|| format!("list the asset repository {}", checkout.display()))?;
        let name = entry.file_name();
        if name.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let file_type = entry.file_type().with_context(|| {
            format!("inspect asset repository entry {}", entry.path().display())
        })?;
        if !file_type.is_dir() && !file_type.is_symlink() {
            continue;
        }
        if !entry.path().join(APP_MANIFEST).is_file() {
            continue;
        }
        ensure!(
            !file_type.is_symlink(),
            "asset repository entry {} must not be a symbolic link",
            entry.path().display()
        );
        let identifier = name
            .to_str()
            .filter(|identifier| valid_repository_app_id(identifier))
            .with_context(|| {
                format!(
                    "asset repository entry {} cannot be an application directory",
                    entry.path().display()
                )
            })?;
        identifiers.push(identifier.to_owned());
    }
    identifiers.sort_unstable();
    Ok(identifiers)
}

/// Lists app directories under apps/; refuses symlinks or invalid names rather than skipping them
/// and under-previewing affected apps.
pub fn catalogued_application_ids(worktree: &Path) -> Result<Vec<String>> {
    let catalog = applications_directory(worktree);
    let entries = match std::fs::read_dir(&catalog) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => {
            return Err(error)
                .with_context(|| format!("list the app catalog {}", catalog.display()));
        }
    };
    let mut identifiers = Vec::new();
    for entry in entries {
        let entry = entry.with_context(|| format!("list the app catalog {}", catalog.display()))?;
        let file_type = entry
            .file_type()
            .with_context(|| format!("inspect app catalog entry {}", entry.path().display()))?;
        ensure!(
            !file_type.is_symlink(),
            "app catalog entry {} must not be a symbolic link",
            entry.path().display()
        );
        if !file_type.is_dir() {
            // `apps/README.md`, `apps/tjm.json` and anything else beside the
            // application directories.
            continue;
        }
        let name = entry.file_name();
        let identifier = name
            .to_str()
            .filter(|identifier| valid_repository_app_id(identifier))
            .with_context(|| {
                format!(
                    "app catalog entry {} cannot be an application directory",
                    entry.path().display()
                )
            })?;
        identifiers.push(identifier.to_owned());
    }
    identifiers.sort_unstable();
    Ok(identifiers)
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::{
        application_of, applications_directory, classify_preview_with_repositories,
        is_markdown_path, own_program_title, valid_repository_app_id, AssetRepositoryCheckout,
        GateScope, GateSelection, PreviewScope, APPS_DIRECTORY, MAX_GATE_SCOPE_APPLICATIONS,
        MUTATOR_TITLE, TERMINAL_TITLE,
    };

    #[test]
    fn the_desktops_own_program_names_are_found_ignoring_letter_case() {
        assert_eq!(own_program_title("mutator"), Some(MUTATOR_TITLE));
        assert_eq!(own_program_title("TERMINAL"), Some(TERMINAL_TITLE));
        assert_eq!(own_program_title("Terminal Pro"), None);
        assert_eq!(own_program_title("SeedTerm"), None);
    }

    #[test]
    fn a_path_lies_in_an_application_only_below_its_directory() {
        let checkout = std::path::Path::new("/checkout");
        assert_eq!(
            applications_directory(checkout),
            checkout.join(APPS_DIRECTORY)
        );
        assert_eq!(
            application_of(&format!("{APPS_DIRECTORY}/focus-timer/src/main.rs")),
            Some(("focus-timer", "src/main.rs"))
        );
        for outside in [
            format!("{APPS_DIRECTORY}/README.md"),
            format!("{APPS_DIRECTORY}/focus-timer"),
            format!("{APPS_DIRECTORY}//src/main.rs"),
            format!("crates/{APPS_DIRECTORY}/shared/src/lib.rs"),
            "src/lib.rs".to_owned(),
        ] {
            assert_eq!(application_of(&outside), None, "{outside}");
        }
    }

    #[test]
    fn an_application_identifier_is_hyphenated_lower_case_ascii_within_48_bytes() {
        assert!(valid_repository_app_id("paint"));
        assert!(valid_repository_app_id("task-manager"));
        assert!(valid_repository_app_id("h2o-2"));
        assert!(valid_repository_app_id(&"a".repeat(48)));

        assert!(!valid_repository_app_id(""));
        assert!(!valid_repository_app_id(&"a".repeat(49)));
        assert!(!valid_repository_app_id("Paint"));
        assert!(!valid_repository_app_id("task_manager"));
        assert!(!valid_repository_app_id("task--manager"));
        assert!(!valid_repository_app_id("-paint"));
        assert!(!valid_repository_app_id("paint-"));
        assert!(!valid_repository_app_id("paint.rs"));
        assert!(!valid_repository_app_id("mál"));
        assert!(!valid_repository_app_id("desktop"));
        assert!(!valid_repository_app_id("mutator"));
    }

    #[test]
    fn markdown_filter_is_a_literal_lowercase_file_suffix() {
        assert!(is_markdown_path("README.md"));
        assert!(is_markdown_path("docs/nested.name.md"));
        assert!(!is_markdown_path("README.MD"));
        assert!(!is_markdown_path("docs.md/example"));
    }

    #[test]
    fn a_gate_scope_is_canonical_bounded_and_reads_back_as_its_records_hold_it() {
        let scope = GateScope::apps([
            "paint".to_owned(),
            "calculator".to_owned(),
            "paint".to_owned(),
        ])
        .unwrap();
        assert_eq!(
            scope,
            GateScope::Apps {
                application_ids: vec!["calculator".to_owned(), "paint".to_owned()],
                theme_references: Vec::new(),
            },
            "a scope sorts and deduplicates whatever it was handed"
        );
        assert_eq!(scope.application_ids(), ["calculator", "paint"]);
        assert!(scope.is_apps());
        assert!(!GateScope::Full.is_apps());
        assert_eq!(GateScope::Full.application_ids(), [] as [String; 0]);

        // The scopes the retired routes recorded keep their canonical form
        // and all left a complete generation, never a registry preview.
        let desktop = GateScope::desktop([
            "paint".to_owned(),
            "calculator".to_owned(),
            "paint".to_owned(),
        ])
        .unwrap();
        assert_eq!(desktop.application_ids(), ["calculator", "paint"]);
        let composed = GateScope::mutator_apps(["paint".to_owned(), "notepad".to_owned()]).unwrap();
        assert_eq!(composed.application_ids(), ["notepad", "paint"]);
        let both = GateScope::desktop_mutator(Vec::new()).unwrap();
        for retired in [&desktop, &composed, &both, &GateScope::Mutator] {
            assert!(!retired.is_apps(), "{retired:?}");
        }

        // Every scope survives its own encoding unchanged, because persisted
        // proofs and the records older builds wrote carry these exact values.
        let many = GateScope::apps((0..9).map(|index| format!("app{index}"))).unwrap();
        for scope in [
            scope,
            GateScope::Full,
            GateScope::Mutator,
            desktop,
            composed,
            both,
            many,
        ] {
            let encoded = serde_json::to_string(&scope).unwrap();
            assert_eq!(
                serde_json::from_str::<GateScope>(&encoded).unwrap(),
                scope,
                "{encoded} did not decode back to the scope that wrote it"
            );
        }
        assert_eq!(
            serde_json::to_string(&GateScope::Mutator).unwrap(),
            r#"{"route":"mutator"}"#
        );
        assert_eq!(
            GateSelection::Gate(GateScope::Full).gate_scope(),
            Some(&GateScope::Full)
        );
        assert!(GateSelection::NoGate.is_no_gate());
        assert_eq!(GateSelection::NoGate.into_gate_scope(), None);
    }

    #[test]
    fn a_decoded_scope_is_refused_unless_this_repository_could_have_produced_it() {
        assert!(GateScope::Full.validate().is_ok());
        assert!(GateScope::Mutator.validate().is_ok());
        assert!(GateScope::desktop(Vec::new()).is_ok());
        assert!(GateScope::desktop_mutator(Vec::new()).is_ok());
        assert!(
            GateScope::apps(Vec::new()).is_err(),
            "a registry preview's scope names something"
        );
        assert!(GateScope::mutator_apps(Vec::new()).is_err());
        assert!(GateScope::apps(["Bad_App".to_owned()]).is_err());
        assert!(GateScope::desktop(["Bad_App".to_owned()]).is_err());
        assert!(GateScope::desktop_mutator(["Bad_App".to_owned()]).is_err());
        assert!(GateScope::apps(
            (0..MAX_GATE_SCOPE_APPLICATIONS).map(|index| format!("app{index}"))
        )
        .is_ok());
        assert!(
            GateScope::apps((0..=MAX_GATE_SCOPE_APPLICATIONS).map(|index| format!("app{index}")))
                .is_err(),
            "a scope larger than the bound is a fault rather than a truncated list"
        );
        assert!(
            GateScope::Apps {
                application_ids: vec!["paint".to_owned(), "calculator".to_owned()],
                theme_references: Vec::new(),
            }
            .validate()
            .is_err(),
            "an unsorted decoded scope is not one this repository wrote"
        );
        assert!(
            GateScope::Apps {
                application_ids: vec!["paint".to_owned(), "paint".to_owned()],
                theme_references: Vec::new(),
            }
            .validate()
            .is_err(),
            "a repeated identifier is not one this repository wrote"
        );
        assert!(
            GateScope::Desktop {
                application_ids: vec!["paint".to_owned(), "calculator".to_owned()],
            }
            .validate()
            .is_err(),
            "a desktop scope carries the same canonical application set contract"
        );
    }

    fn paths(paths: &[&str]) -> Vec<String> {
        paths.iter().map(|path| (*path).to_owned()).collect()
    }

    #[test]
    fn the_preview_rule_reads_only_the_changed_paths() {
        use super::*;
        let temporary = tempfile::tempdir().unwrap();
        let worktree = temporary.path();
        for application in ["first-app", "second-app"] {
            fs::create_dir_all(worktree.join("apps").join(application)).unwrap();
        }
        seeddesk_atomic_file::write(worktree.join("apps/README.md"), "# Apps\n").unwrap();
        seeddesk_atomic_file::write(worktree.join("apps/tjm.json"), "{}\n").unwrap();

        assert_eq!(
            classify_preview(worktree, &paths(&["docs/TESTING.md", "AGENTS.md"])).unwrap(),
            PreviewScope::Documentation
        );
        assert_eq!(
            classify_preview(worktree, &paths(&["apps/second-app/src/main.rs"])).unwrap(),
            PreviewScope::registry(["second-app".to_owned()]).unwrap()
        );
        // Markdown never widens what the other paths select.
        assert_eq!(
            classify_preview(
                worktree,
                &paths(&["apps/first-app/Cargo.toml", "docs/HOT_RELOAD.md"])
            )
            .unwrap(),
            PreviewScope::registry(["first-app".to_owned()]).unwrap()
        );
        // Shared application code reaches every application the checkout
        // carries, and a removed one keeps the name its own paths give it.
        assert_eq!(
            classify_preview(
                worktree,
                &paths(&["crates/apps/shared/src/lib.rs", "apps/gone-app/src/main.rs"])
            )
            .unwrap(),
            PreviewScope::registry([
                "first-app".to_owned(),
                "gone-app".to_owned(),
                "second-app".to_owned()
            ])
            .unwrap()
        );
        // Anything outside the applications is one complete generation: the
        // desktop and Mutator packages as much as the root, and the job
        // definitions a new application brings with it.
        for outside in [
            "crates/seeddesk-desktop/src/main.rs",
            "crates/seeddesk-mutator/src/main.rs",
            "src/compositor.rs",
            "TestJobDefinitions.json",
            "apps/tjm.json",
            "apps/Invalid_Name/src/main.rs",
        ] {
            assert_eq!(
                classify_preview(worktree, &paths(&["apps/first-app/src/main.rs", outside]))
                    .unwrap(),
                PreviewScope::Bundle,
                "{outside}"
            );
        }
        assert_eq!(
            classify_preview(worktree, &[]).unwrap(),
            PreviewScope::Bundle
        );
    }

    #[test]
    fn shared_application_code_without_applications_is_a_whole_generation() {
        use super::*;
        let temporary = tempfile::tempdir().unwrap();
        assert_eq!(
            classify_preview(temporary.path(), &paths(&["crates/apps/shared/src/lib.rs"])).unwrap(),
            PreviewScope::Bundle
        );
        fs::create_dir_all(temporary.path().join("catalog/real")).unwrap();
        fs::create_dir_all(temporary.path().join("apps")).unwrap();
        std::os::unix::fs::symlink(
            temporary.path().join("catalog/real"),
            temporary.path().join("apps/linked-app"),
        )
        .unwrap();
        assert!(
            classify_preview(temporary.path(), &paths(&["crates/apps/shared/src/lib.rs"])).is_err(),
            "a linked application directory is refused rather than skipped"
        );
    }

    #[test]
    fn a_repository_path_lies_in_an_application_only_at_the_repository_top() {
        use super::*;
        assert_eq!(
            repository_of(&format!(
                "{REPOSITORIES_DIRECTORY}/our-apps/focus-timer/src/main.rs"
            )),
            Some(("our-apps", "focus-timer/src/main.rs"))
        );
        assert_eq!(
            application_of(&format!(
                "{REPOSITORIES_DIRECTORY}/our-apps/focus-timer/src/main.rs"
            )),
            Some(("focus-timer", "src/main.rs"))
        );
        for outside in [
            format!("{REPOSITORIES_DIRECTORY}/our-apps/tjm.json"),
            format!("{REPOSITORIES_DIRECTORY}/our-apps"),
            format!("{REPOSITORIES_DIRECTORY}//focus-timer/src/main.rs"),
            "app-repositoriesX/our-apps/focus-timer/x".to_owned(),
        ] {
            assert_eq!(application_of(&outside), None, "{outside}");
        }
        assert_eq!(repository_of("apps/focus-timer/src/main.rs"), None);
    }

    fn repository_with(apps: &[&str]) -> tempfile::TempDir {
        let checkout = tempfile::tempdir().unwrap();
        for app in apps {
            fs::create_dir_all(checkout.path().join(app)).unwrap();
            seeddesk_atomic_file::write(checkout.path().join(app).join(super::APP_MANIFEST), "")
                .unwrap();
        }
        fs::create_dir_all(checkout.path().join("docs")).unwrap();
        fs::create_dir_all(checkout.path().join(".github")).unwrap();
        seeddesk_atomic_file::write(checkout.path().join("tjm.json"), "{}\n").unwrap();
        checkout
    }

    #[test]
    fn a_repository_change_previews_the_applications_it_reaches() {
        use super::*;
        let seeddesk = tempfile::tempdir().unwrap();
        for application in ["notepad", "paint"] {
            fs::create_dir_all(seeddesk.path().join("apps").join(application)).unwrap();
        }
        let first = repository_with(&["focus-timer", "lamp"]);
        let second = repository_with(&["weather-plus"]);
        let repositories = [
            AssetRepositoryCheckout {
                name: "our-apps".to_owned(),
                checkout: first.path().to_owned(),
            },
            AssetRepositoryCheckout {
                name: "more".to_owned(),
                checkout: second.path().to_owned(),
            },
        ];
        let classify = |changed: &[&str]| {
            classify_preview_with_repositories(seeddesk.path(), &repositories, &paths(changed))
                .unwrap()
        };
        let registry =
            |ids: &[&str]| PreviewScope::registry(ids.iter().map(|id| (*id).to_owned())).unwrap();
        assert_eq!(
            classify(&["app-repositories/our-apps/focus-timer/src/main.rs"]),
            registry(&["focus-timer"])
        );
        // A file at the repository's top, or in one of its own directories,
        // reaches every application the repository holds, and nothing else.
        for top in [
            "app-repositories/our-apps/seeddesk-app-repository.toml",
            "app-repositories/our-apps/tjm.json",
            "app-repositories/our-apps/docs/notes.txt",
            "app-repositories/our-apps/.github/workflow.yml",
        ] {
            assert_eq!(
                classify(&[top]),
                registry(&["focus-timer", "lamp"]),
                "{top}"
            );
        }
        // Moving an application out of SeedDesk is one replacement.
        assert_eq!(
            classify(&[
                "apps/notepad/src/main.rs",
                "app-repositories/our-apps/notepad/src/main.rs"
            ]),
            registry(&["notepad"])
        );
        assert_eq!(
            classify(&["app-repositories/more/gone-app/Cargo.toml"]),
            registry(&["gone-app"])
        );
        assert_eq!(
            classify(&["crates/apps/shared/src/lib.rs"]),
            registry(&["focus-timer", "lamp", "notepad", "paint", "weather-plus"])
        );
        assert_eq!(
            classify(&["app-repositories/our-apps/README.md"]),
            PreviewScope::Documentation
        );
        // A repository the host did not name cannot be classified.
        assert_eq!(
            classify(&["app-repositories/elsewhere/focus-timer/src/main.rs"]),
            PreviewScope::Bundle
        );
        assert_eq!(
            classify(&[
                "app-repositories/our-apps/lamp/src/main.rs",
                "src/compositor.rs"
            ]),
            PreviewScope::Bundle
        );
        assert_eq!(
            classify_preview(seeddesk.path(), &paths(&["crates/apps/shared/src/lib.rs"])).unwrap(),
            registry(&["notepad", "paint"])
        );
    }

    #[test]
    fn a_linked_or_misnamed_repository_application_is_refused() {
        use super::*;
        let checkout = repository_with(&["lamp"]);
        let elsewhere = tempfile::tempdir().unwrap();
        seeddesk_atomic_file::write(elsewhere.path().join(APP_MANIFEST), "").unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), checkout.path().join("linked")).unwrap();
        assert!(repository_application_ids(checkout.path()).is_err());
        fs::remove_file(checkout.path().join("linked")).unwrap();
        assert_eq!(
            repository_application_ids(checkout.path()).unwrap(),
            ["lamp"]
        );
        fs::create_dir_all(checkout.path().join("Bad_Name")).unwrap();
        seeddesk_atomic_file::write(checkout.path().join("Bad_Name").join(APP_MANIFEST), "")
            .unwrap();
        assert!(repository_application_ids(checkout.path()).is_err());
    }

    #[test]
    fn a_preview_hands_over_what_it_is_made_of_and_reads_older_records() {
        use super::*;
        let registry = PreviewScope::registry(["paint".to_owned(), "notepad".to_owned()]).unwrap();
        assert_eq!(registry.application_ids(), ["notepad", "paint"]);
        assert_eq!(registry.hand_over(), "apps notepad paint");
        assert_eq!(PreviewScope::Bundle.hand_over(), "runtime");
        assert_eq!(PreviewScope::Documentation.hand_over(), "none");
        // A landing keeps a complete runtime for every range but
        // documentation, the changed applications' included.
        assert_eq!(registry.landing_hand_over(), "runtime");
        assert_eq!(PreviewScope::Bundle.landing_hand_over(), "runtime");
        assert_eq!(PreviewScope::Documentation.landing_hand_over(), "none");
        assert!(PreviewScope::registry(Vec::new()).is_err());
        assert!(PreviewScope::registry(["Bad".to_owned()]).is_err());
        assert!(PreviewScope::Registry {
            application_ids: vec!["b".to_owned(), "a".to_owned()],
            theme_references: Vec::new(),
        }
        .validate()
        .is_err());

        assert_eq!(
            PreviewScope::of_gate_selection(&GateSelection::NoGate),
            PreviewScope::Documentation
        );
        for generation in [
            GateScope::Full,
            GateScope::Mutator,
            GateScope::desktop(["paint".to_owned()]).unwrap(),
            GateScope::mutator_apps(["paint".to_owned()]).unwrap(),
        ] {
            assert_eq!(
                PreviewScope::of_gate_selection(&GateSelection::Gate(generation)),
                PreviewScope::Bundle
            );
        }
        let apps = GateScope::apps(["notepad".to_owned(), "paint".to_owned()]).unwrap();
        assert_eq!(
            PreviewScope::of_gate_selection(&GateSelection::Gate(apps.clone())),
            registry
        );
        assert_eq!(
            registry.gate_selection().unwrap(),
            GateSelection::Gate(apps)
        );
        assert_eq!(
            PreviewScope::Bundle.gate_selection().unwrap(),
            GateSelection::Gate(GateScope::Full)
        );
        let decoded: PreviewScope =
            serde_json::from_str(&serde_json::to_string(&registry).unwrap()).unwrap();
        assert_eq!(decoded, registry);
    }
    #[test]
    fn theme_only_mixed_and_removed_packages_are_scoped_asset_previews() {
        let seeddesk = tempfile::tempdir().unwrap();
        let repository = tempfile::tempdir().unwrap();
        std::fs::create_dir(repository.path().join("warm-paper")).unwrap();
        seeddesk_atomic_file::write(
            repository.path().join("warm-paper/seeddesk-asset.toml"),
            "schema = 1\nkind = 'theme'\nfile = 'theme.json'\n",
        )
        .unwrap();
        let repositories = [AssetRepositoryCheckout {
            name: "example".into(),
            checkout: repository.path().into(),
        }];
        let expected = PreviewScope::assets([], ["repository:example:warm-paper".into()]).unwrap();
        assert_eq!(
            classify_preview_with_repositories(
                seeddesk.path(),
                &repositories,
                &paths(&["app-repositories/example/warm-paper/theme.json"])
            )
            .unwrap(),
            expected
        );
        assert_eq!(expected.hand_over(), "apps");
        assert_eq!(expected.landing_hand_over(), "apps");
        let scope = expected.gate_selection().unwrap();
        assert_eq!(PreviewScope::of_gate_selection(&scope), expected);
        std::fs::create_dir(repository.path().join("calculator")).unwrap();
        seeddesk_atomic_file::write(repository.path().join("calculator/seeddesk-app.toml"), "")
            .unwrap();
        let mixed = classify_preview_with_repositories(
            seeddesk.path(),
            &repositories,
            &paths(&["app-repositories/example/tjm.json"]),
        )
        .unwrap();
        assert_eq!(mixed.application_ids(), ["calculator"]);
        assert_eq!(mixed.theme_references(), ["repository:example:warm-paper"]);
        std::fs::remove_dir_all(repository.path().join("warm-paper")).unwrap();
        assert_eq!(
            classify_preview_with_repositories(
                seeddesk.path(),
                &repositories,
                &paths(&[
                    "app-repositories/example/warm-paper/seeddesk-asset.toml",
                    "app-repositories/example/warm-paper/theme.json"
                ])
            )
            .unwrap(),
            expected
        );
    }

    #[test]
    fn app_only_records_omit_the_optional_theme_field() {
        let scope = PreviewScope::registry(["calculator".into()]).unwrap();
        let bytes = serde_json::to_string(&scope).unwrap();
        assert_eq!(
            bytes,
            r#"{"preview":"registry","application_ids":["calculator"]}"#
        );
        assert_eq!(serde_json::from_str::<PreviewScope>(&bytes).unwrap(), scope);
        assert!(PreviewScope::assets([], []).is_err());
    }

    #[test]
    fn changing_a_package_between_app_and_theme_replaces_both_registry_entries() {
        let seeddesk = tempfile::tempdir().unwrap();
        let repository = tempfile::tempdir().unwrap();
        let package = repository.path().join("example-item");
        std::fs::create_dir(&package).unwrap();
        let app = package.join(super::APP_MANIFEST);
        let theme = package.join("seeddesk-asset.toml");
        let repositories = [AssetRepositoryCheckout {
            name: "example".into(),
            checkout: repository.path().into(),
        }];
        let changed = paths(&[
            "app-repositories/example/example-item/seeddesk-app.toml",
            "app-repositories/example/example-item/seeddesk-asset.toml",
            "app-repositories/example/example-item/theme.json",
        ]);
        let expected = PreviewScope::assets(
            ["example-item".into()],
            ["repository:example:example-item".into()],
        )
        .unwrap();
        seeddesk_atomic_file::write(&app, "").unwrap();
        assert_eq!(
            classify_preview_with_repositories(seeddesk.path(), &repositories, &changed).unwrap(),
            expected,
            "the removed theme and new app must both enter the delta"
        );
        std::fs::remove_file(app).unwrap();
        seeddesk_atomic_file::write(theme, "schema = 1\nkind = 'theme'\nfile = 'theme.json'\n")
            .unwrap();
        assert_eq!(
            classify_preview_with_repositories(seeddesk.path(), &repositories, &changed).unwrap(),
            expected,
            "the removed app and new theme must both enter the delta"
        );
    }
}

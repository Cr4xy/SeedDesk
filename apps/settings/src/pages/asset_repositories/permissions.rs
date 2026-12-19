//! Choices for installed and previewed repository themes. The form keeps
//! focus by row id, but a press belongs only to the displayed version and
//! choices. A refresh cannot turn a withdrawal into an approval.

use crate::service_locale;
use seeddesk_asset_repositories::{
    approvals::{
        self,
        theme_permissions::{self, PackageOrigin},
        Approvals, ThemeDecision, ThemeGrants, ThemeRequest, ThemeSource,
    },
    capabilities::{ThemePermission, ThemePermissions},
    configuration::Configuration,
    lock::{self, LockPurpose, Wait},
    snapshot, Locations, RepositoryName,
};
use seeddesk_control_ui::Row;
use seeddesk_ui::appearance::theme::repository::{
    split_reference, AvailableTheme, AvailableThemes, CatalogueCache, RequestedAccess,
};
use sha2::{Digest, Sha256};

pub(super) fn label(permission: ThemePermission) -> &'static str {
    service_locale::text(match permission {
        ThemePermission::RunModule => "repository.permissions.program",
        ThemePermission::DrawOverlay => "repository.permissions.overlay",
        ThemePermission::ReadScreen => "repository.permissions.screen",
        ThemePermission::ReadPointer => "repository.permissions.pointer",
        ThemePermission::ReactToWindows => "repository.permissions.react_to_windows",
        ThemePermission::DeformWindows => "repository.permissions.deform_windows",
        ThemePermission::LinkControls => "repository.permissions.link_controls",
    })
}

pub(super) const ACTION: &str = "set-theme-permission:";

/// Show only identifiers checked by SeedDesk. A package can choose an
/// arbitrary display label, including one that looks like an instruction.
fn identity(request: &ThemeRequest) -> Option<(String, String)> {
    let (repository, commit, owner) = match &request.source {
        ThemeSource::BuiltIn { .. } => return None,
        ThemeSource::CoDev {
            repository, commit, ..
        }
        | ThemeSource::External {
            repository, commit, ..
        } => (repository, commit, None),
        ThemeSource::Preview {
            repository,
            commit,
            owner,
            ..
        } => (repository, commit, Some(owner)),
    };
    let name = format!("{}/{}", repository.as_str(), request.id);
    let version = &commit[..10];
    let title = match owner {
        Some(owner) => service_locale::format(
            "repository.permissions.preview",
            &[
                ("theme", &name),
                ("commit", version),
                ("owner", &owner[..10]),
            ],
        ),
        None => service_locale::format(
            "repository.permissions.installed",
            &[("theme", &name), ("commit", version)],
        ),
    };
    Some((title, name))
}

struct Offer {
    request: ThemeRequest,
    can_run: bool,
}

fn package(
    entry: &AvailableTheme,
    configuration: &Configuration,
    approvals: Option<&Approvals>,
) -> Option<Offer> {
    let (name, id) = split_reference(&entry.reference)?;
    let repository = RepositoryName::parse(name).ok()?;
    let listed = configuration.repository(&repository);
    let commit = entry.commit.as_deref()?;
    let RequestedAccess {
        source_sha256,
        run_module,
        draw_overlay,
        read_screen,
        read_pointer,
        react_to_windows,
        deform_windows,
        link_controls,
    } = entry.request.as_ref()?;
    let permissions = ThemePermissions(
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
    let origin = if let Some(owner) = &entry.preview_owner {
        PackageOrigin::Preview { owner }
    } else if listed?.trust.is_co_dev() {
        PackageOrigin::CoDev
    } else {
        PackageOrigin::External {
            listed_commit: listed?.approved_commit.as_deref()?,
            approvals: approvals?,
        }
    };
    let module = entry
        .theme
        .bundle
        .as_ref()
        .and_then(|bundle| bundle.wasm.as_ref());
    let can_run = module.is_some_and(|module| {
        listed.is_some_and(|entry| entry.trust.is_co_dev())
            || (entry.preview_owner.is_none()
                && approvals
                    .and_then(|records| records.repository(&repository))
                    .and_then(|record| record.theme_modules.get(id))
                    == Some(&module.sha256))
    });
    let request = theme_permissions::package_request(
        repository,
        id,
        commit,
        source_sha256,
        permissions,
        origin,
    )?;
    Some(Offer { request, can_run })
}

pub(super) struct Choices<'a> {
    pub grants: &'a ThemeGrants,
    pub themes: &'a AvailableThemes,
    pub configuration: Option<&'a Configuration>,
    pub approvals: Option<&'a Approvals>,
}

fn digest(value: &impl serde::Serialize) -> String {
    let bytes = serde_json::to_vec(value).expect("a theme choice contains plain data");
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn action(
    revision: u64,
    decision: Option<&ThemePermissions>,
    request: &ThemeRequest,
    permission: Option<ThemePermission>,
) -> String {
    format!(
        "{ACTION}{}",
        digest(&(request, permission, decision, revision))
    )
}

impl Choices<'_> {
    fn current(&self) -> Vec<Offer> {
        let mut offers = Vec::new();
        if let Some(configuration) = self.configuration {
            offers.extend(
                self.themes
                    .themes
                    .iter()
                    .filter_map(|entry| package(entry, configuration, self.approvals)),
            );
        }
        offers
    }

    pub(super) fn groups(&self, review: Option<&str>) -> (Vec<Row>, Vec<Vec<Row>>) {
        let mut first = Vec::new();
        let mut groups = Vec::new();
        let current = self.current();
        for offer in &current {
            let request = &offer.request;
            let Some((title, name)) = identity(request) else {
                continue;
            };
            let key = format!("package:{}", digest(request));
            let mut rows = vec![Row::heading(&key, title)];
            let decision = self.grants.decision(request);
            let action_id =
                |permission| action(self.grants.revision(), decision, request, permission);
            if decision.is_none() {
                rows.push(Row::text(
                    &format!("{key}:pending"),
                    service_locale::text("repository.permissions.pending"),
                ));
            }
            for &permission in &request.permissions.0 {
                let checked = decision.is_some_and(|granted| granted.0.contains(&permission));
                let available =
                    permission != ThemePermission::RunModule || offer.can_run || checked;
                let mut row = Row::check(
                    format!("{key}:{permission:?}"),
                    if available {
                        label(permission)
                    } else {
                        service_locale::text("repository.permissions.no_program")
                    },
                    checked,
                    available,
                )
                .with_action(action_id(Some(permission)));
                row.personal = !checked;
                rows.push(row);
            }
            if decision.is_none_or(|granted| !granted.0.is_empty()) {
                let message = if decision.is_some() {
                    "repository.permissions.withdraw"
                } else {
                    "repository.permissions.deny"
                };
                rows.push(
                    Row::button(
                        format!("{key}:deny"),
                        service_locale::format(message, &[("theme", &name)]),
                        true,
                    )
                    .with_action(action_id(None)),
                );
            }
            let selected = review.is_some_and(|reference| match &request.source {
                ThemeSource::BuiltIn { .. } => false,
                ThemeSource::CoDev { repository, .. }
                | ThemeSource::External { repository, .. }
                | ThemeSource::Preview { repository, .. } => {
                    split_reference(reference) == Some((repository.as_str(), request.id.as_str()))
                }
            });
            if selected {
                // This hint describes the recipe. Only the independently
                // checked offer above supplies controls and grants.
                if let Some(theme) = review
                    .and_then(|reference| self.themes.find(reference))
                    .map(|entry| &entry.theme)
                {
                    let key_hint = if theme.motion.window_fabric.is_some() {
                        Some("repository.permissions.fabric")
                    } else if theme.reactions.mechanism.is_some() {
                        Some("repository.permissions.gears")
                    } else if theme.wave_field.is_some() {
                        Some("repository.permissions.waves")
                    } else if theme.route.is_some() {
                        Some("repository.permissions.train")
                    } else {
                        None
                    };
                    if let Some(hint) = key_hint {
                        rows.push(Row::text(&format!("{key}:try"), service_locale::text(hint)));
                        rows.push(Row::text(
                            &format!("{key}:motion"),
                            service_locale::text("repository.permissions.motion"),
                        ));
                    }
                }
                first = rows;
            } else {
                groups.push(rows);
            }
        }
        // A preview may hide an installation, or the package may have gone.
        // Saved data can only supply a withdrawal, never a new grant.
        for old in self.grants.decisions() {
            if old.granted.0.is_empty() || current.iter().any(|offer| offer.request == old.request)
            {
                continue;
            }
            let Some((title, name)) = identity(&old.request) else {
                continue;
            };
            let key = format!("inactive:{}", digest(&old.request));
            groups.push(vec![
                Row::heading(&key, title),
                Row::text(
                    &format!("{key}:saved"),
                    service_locale::text("repository.permissions.inactive"),
                ),
                Row::button(
                    format!("{key}:withdraw"),
                    service_locale::format("repository.permissions.withdraw", &[("theme", &name)]),
                    true,
                )
                .with_action(action(
                    self.grants.revision(),
                    Some(&old.granted),
                    &old.request,
                    None,
                )),
            ]);
        }
        (first, groups)
    }

    pub(super) fn change(&self, id: &str) -> Option<ThemeDecision> {
        for offer in self.current() {
            let request = &offer.request;
            let decision = self.grants.decision(request);
            let action_id =
                |permission| action(self.grants.revision(), decision, request, permission);
            if action_id(None) == id {
                return Some(ThemeDecision {
                    request: request.clone(),
                    granted: Default::default(),
                });
            }
            for &permission in &request.permissions.0 {
                if action_id(Some(permission)) == id {
                    let mut granted = decision.cloned().unwrap_or_default();
                    if !granted.0.remove(&permission) {
                        if permission == ThemePermission::RunModule && !offer.can_run {
                            return None;
                        }
                        granted.0.insert(permission);
                    }
                    return Some(ThemeDecision {
                        request: request.clone(),
                        granted,
                    });
                }
            }
        }
        self.grants
            .decisions()
            .iter()
            .find(|old| {
                !old.granted.0.is_empty()
                    && action(
                        self.grants.revision(),
                        Some(&old.granted),
                        &old.request,
                        None,
                    ) == id
            })
            .map(|old| ThemeDecision {
                request: old.request.clone(),
                granted: Default::default(),
            })
    }
}

/// Recheck the catalogue under the same lock held while installing or
/// replacing a preview. Never wait for installation on a person's click.
/// A withdrawal also works if installation is busy or the source is gone.
pub(super) fn save(
    locations: &Locations,
    catalogue: Option<&mut CatalogueCache>,
    expected: &ThemeGrants,
    change: ThemeDecision,
) -> Result<(), service_locale::DeferredText> {
    let withdrawing = expected
        .decision(&change.request)
        .is_some_and(|old| change.granted.0.is_subset(&old.0));
    let _installation = if withdrawing {
        None
    } else {
        let stale = || service_locale::deferred("repository.permissions.changed", &[]);
        let held = lock::acquire(
            &lock::installation_lock(locations),
            LockPurpose::Installation,
            Wait::No,
        )
        .map_err(|_| stale())?
        .ok_or_else(stale)?;
        let catalogue = catalogue.ok_or_else(stale)?;
        catalogue.refresh();
        let current = snapshot::read_whole(locations).map_err(|_| stale())?;
        let configuration = current.configuration.as_ref().map_err(|_| stale())?;
        let matches = catalogue.snapshot().themes.iter().any(|entry| {
            package(entry, configuration, current.approvals.as_ref().ok()).is_some_and(|offer| {
                offer.request == change.request
                    && (offer.can_run || !change.granted.0.contains(&ThemePermission::RunModule))
            })
        });
        if !matches {
            return Err(stale());
        }
        Some(held)
    };
    approvals::set_theme_permissions(locations, expected, change)
        .map(|_| ())
        .map_err(|error| {
            service_locale::with_detail(
                "repository.change.unsaved",
                super::model::shown(error.to_string()),
            )
        })
}

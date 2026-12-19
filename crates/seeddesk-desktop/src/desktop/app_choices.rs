//! Repository qualification for per-app desktop choices.
//!
//! Global shortcuts and saved-window data stay stored under the app's id, with
//! the source repository's name recorded beside them in top-level settings
//! maps. A choice that names a repository counts only for an app of that
//! repository; an unnamed choice counts for whichever app holds the id.
//! Built-in apps have no repository, so a choice made for a repository app
//! never counts for a built-in app that holds the id.

use super::*;
use crate::global_shortcuts as gs;

/// The launch service-context key carrying a repository app's source
/// repository name for the whole life of that launch.
pub(super) const CATALOG_REPOSITORY_CONTEXT: &str = "catalog_repository";

/// The source repository of the catalog app `application_id`, if any.
pub(super) fn catalog_repository_for(application_id: &str) -> Option<String> {
    catalog_applications()
        .iter()
        .find(|application| application.id == application_id)
        .and_then(|application| application.repository.clone())
}

/// The source repository a service request comes from: the launch's
/// `catalog_repository` service context, or, for a launch started without one
/// (such as a background half), the current catalog app's repository.
/// Desktop-entry callers never carry a catalog repository.
pub(super) fn requesting_repository(
    application_id: &str,
    origin: &DesktopServiceOrigin,
) -> Option<String> {
    if application_id.starts_with("desktop:") {
        return None;
    }
    origin
        .service_context
        .get(CATALOG_REPOSITORY_CONTEXT)
        .filter(|repository| !repository.is_empty())
        .cloned()
        .or_else(|| catalog_repository_for(application_id))
}

/// Whether the choice recorded under `id` counts for a caller from `repository`.
/// Unnamed choices count for whichever app holds the id; named choices count
/// only for that repository.
pub(super) fn counts_for(
    names: &BTreeMap<String, String>,
    id: &str,
    repository: Option<&str>,
) -> bool {
    names
        .get(id)
        .is_none_or(|recorded| repository == Some(recorded.as_str()))
}

/// Records `repository` beside `id`, or clears the entry when `repository` is
/// `None` (a built-in app with no source repository).
pub(super) fn set_repository(
    names: &mut BTreeMap<String, String>,
    id: &str,
    repository: Option<String>,
) {
    match repository {
        Some(repository) => {
            names.insert(id.to_owned(), repository);
        }
        None => {
            names.remove(id);
        }
    }
}

/// The declared catalog app ids that currently hold non-null saved window data.
pub(super) fn startup_data_app_ids(arrangements: &[StartupArrangement]) -> BTreeSet<&str> {
    arrangements
        .iter()
        .flat_map(|arrangement| &arrangement.windows)
        .filter_map(|window| match (&window.program, &window.state) {
            (PinnedProgram::Declared(id), Some(_)) => Some(id.as_str()),
            _ => None,
        })
        .collect()
}

/// Validates both top-level repository-name maps against their bounds.
/// Entries whose app id currently has nothing saved are harmless and permitted.
pub(super) fn valid_choice_repositories(persistent: &PersistentState) -> bool {
    let valid_map = |names: &BTreeMap<String, String>, limit: usize| {
        names.len() <= limit
            && names.iter().all(|(id, repository)| {
                gs::bounded_text(id, 256) && gs::bounded_text(repository, 256)
            })
    };
    valid_map(&persistent.shortcut_repositories, gs::MAX_SAVED)
        && valid_map(&persistent.startup_data_repositories, MAX_STARTUP_WINDOWS)
}

/// Records the current catalog's repository names beside already-saved
/// unnamed shortcuts and saved-window data on restore, and drops stale
/// `startup_data_repositories` entries whose app no longer has saved data.
///
/// Leaves a first session's null persistent state untouched, and writes only
/// when an entry changed and the resulting settings still fit within bounds.
pub(super) fn name_unnamed_choices(state: &mut DesktopState) {
    if state.persistent_state.is_null() {
        return;
    }
    let current = persistent_state(state);
    let mut shortcut_repositories = current.shortcut_repositories.clone();
    let mut startup_data_repositories = current.startup_data_repositories.clone();
    let windows_with_data = startup_data_app_ids(&current.startup_arrangements);
    startup_data_repositories.retain(|id, _| windows_with_data.contains(id.as_str()));

    for application in catalog_applications().iter() {
        let Some(repository) = application.repository.as_deref() else {
            continue;
        };
        if current
            .application_shortcuts
            .iter()
            .any(|assignment| assignment.application == application.id)
            && !shortcut_repositories.contains_key(&application.id)
        {
            shortcut_repositories.insert(application.id.clone(), repository.to_owned());
        }
        if windows_with_data.contains(application.id.as_str())
            && !startup_data_repositories.contains_key(&application.id)
        {
            startup_data_repositories.insert(application.id.clone(), repository.to_owned());
        }
    }

    if shortcut_repositories == current.shortcut_repositories
        && startup_data_repositories == current.startup_data_repositories
    {
        return;
    }

    let mut kept = owned_persistent_state(state);
    kept.shortcut_repositories = shortcut_repositories;
    kept.startup_data_repositories = startup_data_repositories;
    if !valid_choice_repositories(&kept) || !persistent_state_fits(&kept) {
        return;
    }
    update_persistent_state(state, |persistent| {
        persistent.shortcut_repositories = kept.shortcut_repositories;
        persistent.startup_data_repositories = kept.startup_data_repositories;
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::tests::{catalog_app, desk_state, hold_catalog};
    use seeddesk_core::desktop_protocol::DesktopServiceProcess;

    fn origin() -> DesktopServiceOrigin {
        DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: DesktopServiceProcess {
                pid: 41,
                start_ticks: 100,
                program: "/fixture".to_owned(),
            },
            delegated: None,
            bus_application_id: None,
        }
    }

    #[test]
    fn launch_context_carries_repository_only_for_repository_catalog_apps() {
        let mut repo_app = catalog_app("viewer", 800, 600);
        repo_app.repository = Some("photos".to_owned());
        let builtin_app = catalog_app("notepad", 800, 600);
        let _catalog = hold_catalog(vec![repo_app, builtin_app]);

        let mut state = desk_state();
        let rect = Rect {
            x: 10,
            y: 10,
            width: 800,
            height: 600,
        };

        let mut repo_launch =
            launch_application("viewer", rect, LaunchSize::Desktop, BTreeMap::new());
        register_application_launches(&mut state, &mut repo_launch);
        let DesktopAction::LaunchApplication {
            service_context, ..
        } = repo_launch
        else {
            panic!("expected repository launch action");
        };
        assert_eq!(
            service_context
                .get(CATALOG_REPOSITORY_CONTEXT)
                .map(String::as_str),
            Some("photos")
        );

        let mut builtin_launch =
            launch_application("notepad", rect, LaunchSize::Desktop, BTreeMap::new());
        if let DesktopAction::LaunchApplication {
            service_context, ..
        } = &mut builtin_launch
        {
            service_context.insert(CATALOG_REPOSITORY_CONTEXT.to_owned(), "stale".to_owned());
        }
        register_application_launches(&mut state, &mut builtin_launch);
        let DesktopAction::LaunchApplication {
            service_context, ..
        } = builtin_launch
        else {
            panic!("expected built-in launch action");
        };
        assert!(!service_context.contains_key(CATALOG_REPOSITORY_CONTEXT));

        let mut entry_launch = launch_application(
            DESKTOP_ENTRY_APPLICATION_ID,
            rect,
            LaunchSize::Program,
            BTreeMap::new(),
        );
        if let DesktopAction::LaunchApplication {
            service_context, ..
        } = &mut entry_launch
        {
            service_context.insert(CATALOG_REPOSITORY_CONTEXT.to_owned(), "stale".to_owned());
        }
        register_application_launches(&mut state, &mut entry_launch);
        let DesktopAction::LaunchApplication {
            service_context, ..
        } = entry_launch
        else {
            panic!("expected desktop entry launch action");
        };
        assert!(!service_context.contains_key(CATALOG_REPOSITORY_CONTEXT));
    }

    #[test]
    fn requesting_repository_prefers_launch_context_and_falls_back_for_background_parts() {
        let mut studio = catalog_app("viewer", 800, 600);
        studio.repository = Some("studio".to_owned());
        let builtin = catalog_app("notepad", 800, 600);
        let _catalog = hold_catalog(vec![studio, builtin]);

        let mut with_context = origin();
        with_context
            .service_context
            .insert(CATALOG_REPOSITORY_CONTEXT.to_owned(), "photos".to_owned());
        assert_eq!(
            requesting_repository("viewer", &with_context).as_deref(),
            Some("photos")
        );

        let empty_context = origin();
        assert_eq!(
            requesting_repository("viewer", &empty_context).as_deref(),
            Some("studio")
        );
        assert_eq!(requesting_repository("notepad", &empty_context), None);
        assert_eq!(
            requesting_repository("desktop:org.example.App", &with_context),
            None
        );
    }

    #[test]
    fn choice_rule_distinguishes_repositories_and_unnamed_entries() {
        let mut names = BTreeMap::new();
        assert!(counts_for(&names, "viewer", None));
        assert!(counts_for(&names, "viewer", Some("photos")));

        set_repository(&mut names, "viewer", Some("photos".to_owned()));
        assert!(counts_for(&names, "viewer", Some("photos")));
        assert!(!counts_for(&names, "viewer", Some("studio")));
        assert!(!counts_for(&names, "viewer", None));

        set_repository(&mut names, "viewer", None);
        assert!(names.is_empty());
        assert!(counts_for(&names, "viewer", None));
        assert!(counts_for(&names, "viewer", Some("studio")));
    }
}

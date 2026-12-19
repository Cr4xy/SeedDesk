//! What one commit of an external repository asks for, as the Asset
//! Repositories page shows it before the person approves or updates it.
//!
//! The Mutator reads every package manifest of the commit it offers without
//! building or running anything, and records the result as the repository's
//! candidate profile. The approval record identifies the approved commit
//! and its app capabilities. The page explains the highest app risk and
//! then lists each app's declarations and which themes request permissions
//! or include a program. Each fact is a complete translated phrase. A
//! translated list pattern joins them in the language's own word order.
//! Inside sentences an app is named by its identifier alone; titles that say
//! more than the identifier, domains, theme names and manifest problems with
//! their folders are the repository's own words, shown in rows of their own
//! with hidden and control characters named.
//!
//! For an update, the page also compares the newer commit with what the
//! person approved before and says, right above the button, whether it asks
//! for any new apps, themes, programs or app permissions. A theme's own
//! permission requests are listed separately from the update decision.

use super::model::{raw_line, raw_rows, MAX_RAW_ROW_BYTES};
use seeddesk_asset_repositories::{
    approvals::ApprovedRepository,
    assets::PackageProblem,
    capabilities::{
        self, AppCapabilities, CapabilityEscalation, CapabilityFact, RepositoryRiskProfile,
        RiskLevel,
    },
    channel_peers::{self, NetworkedApp},
};
use seeddesk_control_ui::Row;
use seeddesk_ui::hidden_characters;

struct ShownApp<'a> {
    id: &'a str,
    title: Option<&'a str>,
    facts: Vec<CapabilityFact>,
    capabilities: AppCapabilities,
}

fn shown_title<'a>(title: &'a str, id: &str) -> Option<&'a str> {
    (!title.is_empty() && !capabilities::title_is_identifier(title, id)).then_some(title)
}

/// What a commit asks for, from either its inspected profile or the record of
/// what the person approved.
pub(super) struct Shown<'a> {
    highest: RiskLevel,
    apps: Vec<ShownApp<'a>>,
    themes: Vec<&'a str>,
    /// Only an inspected manifest lists requests. The approval file records
    /// neither this list nor the person's separate decisions.
    requests: Vec<(&'a str, &'a capabilities::ThemePermissions)>,
    /// The themes that bring a program.
    programs: Vec<&'a str>,
    problems: &'a [PackageProblem],
}

impl<'a> Shown<'a> {
    pub(super) fn of_profile(profile: &'a RepositoryRiskProfile) -> Self {
        let apps = profile
            .apps
            .iter()
            .map(|(id, app)| ShownApp {
                id,
                title: shown_title(&app.title, id),
                facts: app.facts.clone(),
                capabilities: app.capabilities.clone(),
            })
            .collect::<Vec<_>>();
        Self {
            highest: profile.highest_risk,
            apps,
            themes: profile.themes.iter().map(String::as_str).collect(),
            requests: profile
                .themes
                .iter()
                .filter(|id| seeddesk_asset_repositories::assets::valid_theme_id(id))
                .filter_map(|id| {
                    let request = profile.theme_permissions.get(id)?;
                    (!request.0.is_empty()).then_some((id.as_str(), request))
                })
                .collect(),
            programs: profile.theme_modules.keys().map(String::as_str).collect(),
            problems: &profile.problems,
        }
    }

    /// What the person approved. The record keeps no titles; when an app is
    /// installed under a title that says more than its identifier, that title
    /// is shown on a row of its own.
    pub(super) fn of_record(
        record: &'a ApprovedRepository,
        title: impl Fn(&str) -> Option<&'a str>,
    ) -> Self {
        let apps = record
            .apps
            .iter()
            .map(|(id, app)| ShownApp {
                id,
                title: title(id).and_then(|title| shown_title(title, id)),
                facts: app.facts(),
                capabilities: app.capabilities.clone(),
            })
            .collect::<Vec<_>>();
        Self {
            highest: record.highest_risk,
            apps,
            themes: record.themes.iter().map(String::as_str).collect(),
            requests: Vec::new(),
            programs: record.theme_modules.keys().map(String::as_str).collect(),
            problems: &[],
        }
    }
}

pub(super) fn risk_key(level: RiskLevel) -> &'static str {
    match level {
        RiskLevel::IsolatedOffline => "repository.risk.isolated_offline",
        RiskLevel::LocalAccess => "repository.risk.local_access",
        RiskLevel::NetworkAccess => "repository.risk.network_access",
        RiskLevel::UnconfinedHost => "repository.risk.unconfined_host",
    }
}

/// The sentence for `level` of a commit some of whose themes bring a program:
/// the lowest risk is never claimed without saying so.
pub(super) fn risk_with_programs_key(level: RiskLevel) -> &'static str {
    match level {
        RiskLevel::IsolatedOffline => "repository.risk.isolated_offline.programs",
        other => risk_key(other),
    }
}

/// All repository apps (external and development) run in the capability sandbox except
/// UnconfinedHost, so a commit with an unconfined app is never described as sandboxed.
pub(super) fn enforcement_key(level: RiskLevel) -> &'static str {
    match level {
        RiskLevel::UnconfinedHost => "repository.risk.enforcement.unconfined",
        RiskLevel::IsolatedOffline | RiskLevel::LocalAccess | RiskLevel::NetworkAccess => {
            "repository.risk.enforcement"
        }
    }
}

fn device(vendor: u16, product: u16) -> String {
    let id = format!("{vendor:04x}:{product:04x}");
    match super::usb_names::name(vendor, product) {
        Some(name) => format!("{name} ({id})"),
        None => id,
    }
}

fn fact(fact: &CapabilityFact) -> (String, Option<&[String]>) {
    use crate::service_locale::{format, text};
    match fact {
        CapabilityFact::NetworkNone => (text("repository.fact.network_none").to_owned(), None),
        CapabilityFact::NetworkDomains(domains) => (
            text("repository.fact.network_domains").to_owned(),
            Some(domains),
        ),
        CapabilityFact::NetworkInternet => {
            (text("repository.fact.network_internet").to_owned(), None)
        }
        CapabilityFact::Background => (text("repository.fact.background").to_owned(), None),
        CapabilityFact::Noninteractive => (text("repository.fact.noninteractive").to_owned(), None),
        CapabilityFact::Midi => (text("repository.fact.midi").to_owned(), None),
        CapabilityFact::Recording => (text("repository.fact.recording").to_owned(), None),
        CapabilityFact::InspectDesktop => {
            (text("repository.fact.inspect_desktop").to_owned(), None)
        }
        CapabilityFact::ControlDesktop => {
            (text("repository.fact.control_desktop").to_owned(), None)
        }
        CapabilityFact::Tray => (text("repository.fact.tray").to_owned(), None),
        CapabilityFact::Hid { vendor, product } => (
            format(
                "repository.fact.hid",
                &[("device", &device(*vendor, *product))],
            ),
            None,
        ),
        CapabilityFact::MutatorAttention => {
            (text("repository.fact.mutator_attention").to_owned(), None)
        }
        CapabilityFact::Keyring => (text("repository.fact.keyring").to_owned(), None),
        CapabilityFact::AppIpc(channel) => (
            format("repository.fact.app_ipc", &[("channel", channel)]),
            None,
        ),
        CapabilityFact::HostAccess => (text("repository.fact.host_access").to_owned(), None),
    }
}

fn escalation(escalation: &CapabilityEscalation) -> (String, Option<&[String]>) {
    use crate::service_locale::text;
    match escalation {
        CapabilityEscalation::NetworkNoneToDomains(domains) => (
            text("repository.escalation.network_none_to_domains").to_owned(),
            Some(domains),
        ),
        CapabilityEscalation::NetworkDomainsAdded(domains) => (
            text("repository.escalation.network_domains_added").to_owned(),
            Some(domains),
        ),
        CapabilityEscalation::NetworkDomainsToInternet => (
            text("repository.escalation.network_domains_to_internet").to_owned(),
            None,
        ),
        CapabilityEscalation::NetworkNoneToInternet => (
            text("repository.escalation.network_none_to_internet").to_owned(),
            None,
        ),
        CapabilityEscalation::BackgroundAdded => fact(&CapabilityFact::Background),
        CapabilityEscalation::NoninteractiveAdded => fact(&CapabilityFact::Noninteractive),
        CapabilityEscalation::MidiAdded => fact(&CapabilityFact::Midi),
        CapabilityEscalation::RecordingAdded => fact(&CapabilityFact::Recording),
        CapabilityEscalation::InspectDesktopAdded => fact(&CapabilityFact::InspectDesktop),
        CapabilityEscalation::ControlDesktopAdded => fact(&CapabilityFact::ControlDesktop),
        CapabilityEscalation::TrayAdded => fact(&CapabilityFact::Tray),
        CapabilityEscalation::HidDeviceAdded(added) => (
            fact(&CapabilityFact::Hid {
                vendor: added.vendor,
                product: added.product,
            })
            .0,
            None,
        ),
        CapabilityEscalation::MutatorAttentionAdded => fact(&CapabilityFact::MutatorAttention),
        CapabilityEscalation::KeyringAdded => fact(&CapabilityFact::Keyring),
        CapabilityEscalation::AppIpcAdded(channel) => {
            (fact(&CapabilityFact::AppIpc(channel.clone())).0, None)
        }
        CapabilityEscalation::HostAccessAdded => fact(&CapabilityFact::HostAccess),
    }
}

fn listed(
    rows: &mut Vec<Row>,
    origin: &str,
    name: &str,
    items: Vec<(String, Option<&[String]>)>,
    keys: [&'static str; 3],
) {
    let [inline, follow, domains_key] = keys;
    let format = |key: &str, arguments: &[(&str, &str)]| {
        seeddesk_app_services::regional::format_message(
            &crate::service_locale::CATALOG,
            key,
            arguments,
            None,
        )
        .ok()
    };
    let joined = items.iter().try_fold(None::<String>, |list, (item, _)| {
        Some(Some(match list {
            None => item.clone(),
            Some(list) => format("repository.facts.join", &[("value", &list), ("next", item)])?,
        }))
    });
    let row = joined
        .flatten()
        .and_then(|list| format(inline, &[("name", name), ("facts", &list)]))
        .filter(|row| row.len() <= MAX_RAW_ROW_BYTES);
    if let Some(row) = row {
        rows.push(Row::text(origin, row));
    } else {
        rows.push(Row::text(
            origin,
            crate::service_locale::format(follow, &[("name", name)]),
        ));
        for (index, (item, _)) in items.iter().enumerate() {
            rows.push(Row::text(&format!("{origin}:{index}"), item.as_str()));
        }
    }
    let mut domains = items
        .iter()
        .filter_map(|(_, domains)| *domains)
        .flatten()
        .map(String::as_str)
        .collect::<Vec<_>>();
    if !domains.is_empty() {
        domains.sort_unstable();
        domains.dedup();
        let list = format!("{origin}:domains");
        rows.push(Row::text(
            &list,
            crate::service_locale::format(domains_key, &[("name", name)]),
        ));
        raw_rows(rows, &list, &domains.join(", "));
    }
}

/// The sentence naming `apps`, which have network access and share `channel`
/// with the app called `name`, within one row: as many as fit, then `…`.
fn channel_peer_row(name: &str, channel: &str, apps: &[&str]) -> Option<String> {
    let row = |apps: &[&str], more: bool| {
        let mut list = apps.join(", ");
        if more {
            list.push_str(", …");
        }
        seeddesk_app_services::regional::format_message(
            &crate::service_locale::CATALOG,
            "repository.profile.channel_peer",
            &[("name", name), ("channel", channel), ("apps", &list)],
            None,
        )
        .ok()
        .filter(|text| text.len() <= MAX_RAW_ROW_BYTES)
    };
    (1..=apps.len())
        .rev()
        .find_map(|shown| row(&apps[..shown], shown < apps.len()))
}

/// How many characters of a problem's folder its row shows: more than a
/// valid package folder holds, so only a folder already refused is cut.
const MAX_PROBLEM_FOLDER_CHARS: usize = 64;

fn problem_folder(directory: &std::path::Path) -> String {
    let name = directory.to_string_lossy();
    let shown = hidden_characters::on_one_line(&name);
    let kept = hidden_characters::shorten(&shown, MAX_PROBLEM_FOLDER_CHARS);
    if kept.len() == shown.len() {
        shown.into_owned()
    } else {
        format!("{kept}…")
    }
}

/// Lists blocking problems or per-app declarations. For offline apps, names networked peers sharing
/// a message channel (in this commit or other installed repos); if an app also holds Control
/// Desktop, notes its network restriction does not hold because it can send via other apps.
pub(super) fn profile_rows(
    rows: &mut Vec<Row>,
    origin: &str,
    intro: String,
    shown: &Shown,
    repository: &str,
    installed: &[NetworkedApp],
) {
    rows.push(Row::text(origin, intro));
    if !shown.problems.is_empty() {
        let problems = format!("{origin}:problems");
        rows.push(Row::text(
            &problems,
            crate::service_locale::text("repository.profile.problems"),
        ));
        for (index, problem) in shown.problems.iter().enumerate() {
            let origin = format!("{problems}:{index}");
            rows.push(Row::text(
                &origin,
                crate::service_locale::text("repository.profile.problem.where"),
            ));
            raw_line(
                rows,
                &format!("{origin}:folder"),
                &problem_folder(&problem.directory),
            );
            raw_line(rows, &origin, &problem.message);
        }
        return;
    }
    let has_control_desktop = shown
        .apps
        .iter()
        .any(|app| app.capabilities.control_desktop);
    if shown.highest == RiskLevel::UnconfinedHost {
        rows.push(Row::heading(
            &format!("{origin}:warning"),
            crate::service_locale::text("repository.risk.unconfined.heading"),
        ));
    }
    if has_control_desktop {
        rows.push(Row::warning(
            &format!("{origin}:control_desktop"),
            crate::service_locale::text("repository.risk.control_desktop.warning"),
        ));
    }
    rows.push(Row::text(
        &format!("{origin}:risk"),
        crate::service_locale::text(if shown.highest == RiskLevel::UnconfinedHost {
            risk_key(shown.highest)
        } else if has_control_desktop {
            "repository.risk.control_desktop"
        } else if shown.programs.is_empty() {
            risk_key(shown.highest)
        } else {
            risk_with_programs_key(shown.highest)
        }),
    ));
    rows.push(Row::text(
        &format!("{origin}:enforcement"),
        crate::service_locale::text(enforcement_key(shown.highest)),
    ));
    // A domain list is the easiest declaration to read as more than it is.
    if shown.apps.iter().any(|app| {
        !app.facts.contains(&CapabilityFact::HostAccess)
            && app
                .facts
                .iter()
                .any(|fact| matches!(fact, CapabilityFact::NetworkDomains(_)))
    }) {
        rows.push(Row::text(
            &format!("{origin}:enforcement:domains"),
            crate::service_locale::text("repository.risk.enforcement.domains"),
        ));
    }
    if shown.apps.is_empty() && shown.themes.is_empty() {
        rows.push(Row::text(
            &format!("{origin}:empty"),
            crate::service_locale::text("repository.profile.empty"),
        ));
    }
    let networked = installed
        .iter()
        .filter(|app| app.repository != repository)
        .cloned()
        .chain(
            shown
                .apps
                .iter()
                .filter(|app| {
                    channel_peers::reaches_network(&app.capabilities)
                        && !app.capabilities.app_ipc.is_empty()
                })
                .map(|app| NetworkedApp {
                    repository: repository.to_owned(),
                    id: app.id.to_owned(),
                    channels: app.capabilities.app_ipc.iter().cloned().collect(),
                }),
        )
        .collect::<Vec<_>>();
    for app in &shown.apps {
        // Unconfined access reaches the network whatever the app declares.
        let unconfined = app.facts.contains(&CapabilityFact::HostAccess);
        let app_origin = format!("{origin}:app:{}", app.id);
        if let Some(title) = app.title {
            let title_origin = format!("{app_origin}:title");
            rows.push(Row::text(
                &title_origin,
                crate::service_locale::format("repository.profile.app.title", &[("name", app.id)]),
            ));
            raw_line(rows, &title_origin, title);
        }
        listed(
            rows,
            &app_origin,
            app.id,
            app.facts
                .iter()
                .filter(|item| !(unconfined && **item == CapabilityFact::NetworkNone))
                .map(fact)
                .collect(),
            [
                "repository.profile.app",
                "repository.profile.app.follow",
                "repository.profile.domains",
            ],
        );
        if app.capabilities.control_desktop {
            rows.push(Row::warning(
                &format!("{app_origin}:control_desktop"),
                crate::service_locale::format(
                    "repository.profile.control_desktop_warning",
                    &[("name", app.id)],
                ),
            ));
        }
        if app.capabilities.control_desktop && channel_peers::held_from_internet(&app.capabilities)
        {
            rows.push(Row::text(
                &format!("{app_origin}:control_network"),
                crate::service_locale::format(
                    "repository.profile.control_network",
                    &[("name", app.id)],
                ),
            ));
        }
        let peers = channel_peers::peers(repository, app.id, &app.capabilities, &networked);
        for (index, channel) in app.capabilities.app_ipc.iter().enumerate() {
            let apps = peers
                .iter()
                .filter(|peer| peer.channel == *channel)
                .map(|peer| peer.app.as_str())
                .collect::<Vec<_>>();
            if let Some(row) = channel_peer_row(app.id, channel, &apps) {
                rows.push(Row::text(&format!("{app_origin}:peer:{index}"), row));
            }
        }
    }
    if !shown.themes.is_empty() {
        let themes = format!("{origin}:themes");
        rows.push(Row::text(
            &themes,
            crate::service_locale::text("repository.profile.themes"),
        ));
        raw_rows(rows, &themes, &shown.themes.join(", "));
    }
    if !shown.requests.is_empty() {
        rows.push(Row::text(
            &format!("{origin}:requests"),
            crate::service_locale::text("repository.profile.requests"),
        ));
        for (index, &(theme, request)) in shown.requests.iter().enumerate() {
            for &permission in &request.0 {
                rows.push(Row::text(
                    &format!("{origin}:request:{index}:{permission:?}"),
                    crate::service_locale::format(
                        "repository.profile.request",
                        &[
                            ("theme", theme),
                            ("permission", super::permissions::label(permission)),
                        ],
                    ),
                ));
            }
        }
    }
    if !shown.programs.is_empty() {
        let programs = format!("{origin}:programs");
        rows.push(Row::text(
            &programs,
            crate::service_locale::text("repository.profile.theme_programs"),
        ));
        raw_rows(rows, &programs, &shown.programs.join(", "));
    }
}

/// Renders changes between candidate and approved record (or notes if no approval is recorded).
/// Theme programs are compared only while the approved ones remain readable, and the page reports
/// when they cannot.
pub(super) fn diff_rows(
    rows: &mut Vec<Row>,
    origin: &str,
    record: Option<&ApprovedRepository>,
    programs_readable: bool,
    candidate: &RepositoryRiskProfile,
) {
    let Some(record) = record else {
        rows.push(Row::text(
            origin,
            crate::service_locale::text("repository.diff.unrecorded"),
        ));
        return;
    };
    let diff = capabilities::diff_repository_capabilities(
        &record.apps,
        &record.themes,
        programs_readable.then_some(&record.theme_modules),
        candidate,
    );
    if diff.requires_approval() || !diff.changed_programs.is_empty() {
        rows.push(Row::text(
            origin,
            crate::service_locale::text("repository.diff.more"),
        ));
        if !diff.added_apps.is_empty() {
            let apps = format!("{origin}:apps");
            rows.push(Row::text(
                &apps,
                crate::service_locale::text("repository.diff.apps"),
            ));
            raw_rows(rows, &apps, &diff.added_apps.join(", "));
        }
        if !diff.added_themes.is_empty() {
            let themes = format!("{origin}:themes");
            rows.push(Row::text(
                &themes,
                crate::service_locale::text("repository.diff.themes"),
            ));
            raw_rows(rows, &themes, &diff.added_themes.join(", "));
        }
        if !diff.changed_programs.is_empty() {
            let programs = format!("{origin}:programs");
            rows.push(Row::text(
                &programs,
                crate::service_locale::text("repository.diff.theme_programs"),
            ));
            raw_rows(rows, &programs, &diff.changed_programs.join(", "));
        }
        for (id, escalations) in &diff.escalations {
            listed(
                rows,
                &format!("{origin}:app:{id}"),
                id,
                escalations.iter().map(escalation).collect(),
                [
                    "repository.diff.app",
                    "repository.diff.app.follow",
                    "repository.diff.domains",
                ],
            );
            if escalations.contains(&CapabilityEscalation::ControlDesktopAdded) {
                rows.push(Row::warning(
                    &format!("{origin}:app:{id}:control_desktop"),
                    crate::service_locale::format(
                        "repository.diff.control_desktop_warning",
                        &[("name", id)],
                    ),
                ));
            }
        }
    } else {
        rows.push(Row::text(
            origin,
            crate::service_locale::text("repository.diff.no_new_apps_or_access"),
        ));
    }
    let mut removed = diff
        .removed_apps
        .iter()
        .chain(&diff.removed_themes)
        .map(String::as_str)
        .collect::<Vec<_>>();
    if !removed.is_empty() {
        removed.sort_unstable();
        let list = format!("{origin}:removed");
        rows.push(Row::text(
            &list,
            crate::service_locale::text("repository.diff.removed"),
        ));
        raw_rows(rows, &list, &removed.join(", "));
    }
}

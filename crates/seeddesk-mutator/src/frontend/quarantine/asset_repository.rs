//! Displays external asset-repo reviews strictly from the host's static `AssetRepositoryFactSheet`,
//! never conversation text. All repo-supplied values (names, IDs, domains, channels, paths, crates,
//! errors) are escaped and bounded, sharing a line with SeedDesk prose only when checked or
//! admitted by `seeddesk_asset_repositories::capabilities::fits_in_a_sentence`.

use super::{detail, path_and_reason, plural, shown, OMITTED_NAMED};
use crate::quarantine::{
    AssetRepoBuildTrap, AssetRepoBuildTrapKind, AssetRepositoryFactSheet, PrFactSheet,
};
use crate::ui::view::panels_localization::{format as panel_format, text as panel_text};
use crate::ui::view::quarantine::{QuarantineBanner, QuarantineDetail, QuarantineTone};
use seeddesk_asset_repositories::capabilities::{
    CapabilityEscalation, CapabilityFact, HidDeviceCapability, RiskLevel,
};
use seeddesk_asset_repositories::capabilities::{
    RepositoryRiskProfile, ThemePermission, ThemePermissions,
};

pub(super) fn asset_risk_label(risk: RiskLevel) -> (&'static str, QuarantineTone) {
    match risk {
        RiskLevel::IsolatedOffline => (
            panel_text("quarantine.asset.risk.isolated"),
            QuarantineTone::Good,
        ),
        RiskLevel::LocalAccess => (
            panel_text("quarantine.asset.risk.local"),
            QuarantineTone::Caution,
        ),
        RiskLevel::NetworkAccess => (
            panel_text("quarantine.asset.risk.network"),
            QuarantineTone::Advisory,
        ),
        RiskLevel::UnconfinedHost => (
            panel_text("quarantine.asset.risk.unconfined"),
            QuarantineTone::Alarm,
        ),
    }
}

/// How severe a tone reads, so two judgements can be combined without
/// either softening the other.
fn severity(tone: QuarantineTone) -> u8 {
    match tone {
        QuarantineTone::Alarm => 4,
        QuarantineTone::Advisory => 3,
        QuarantineTone::Caution => 2,
        QuarantineTone::Good => 1,
        QuarantineTone::Plain | QuarantineTone::Dim | QuarantineTone::Heading => 0,
    }
}

/// Computes the risk pill as the more severe of changed-file risk and requested app access, naming
/// both on a tie. Neither a capability escalation nor an app's low access request can soften a
/// severe finding.
pub(super) fn combined_risk(
    sheet: &PrFactSheet,
    asset: &AssetRepositoryFactSheet,
) -> (String, QuarantineTone) {
    let (files, files_tone) = super::risk_label(sheet.overall_risk_tier);
    let (mut access, mut access_tone) = asset_risk_label(asset.risk_profile.highest_risk);
    if asset.risk_profile.highest_risk != RiskLevel::UnconfinedHost
        && asset
            .risk_profile
            .apps
            .values()
            .any(|app| app.capabilities.control_desktop)
    {
        access = panel_text("quarantine.asset.risk.control_desktop");
        access_tone = QuarantineTone::Alarm;
    }
    // A commit some of whose themes bring a program never reads as harmless.
    if !asset.risk_profile.theme_modules.is_empty()
        && severity(access_tone) < severity(QuarantineTone::Caution)
    {
        access = panel_text("quarantine.asset.risk.isolated_programs");
        access_tone = QuarantineTone::Caution;
    }
    if escalation_count(asset) > 0 && severity(access_tone) < severity(QuarantineTone::Advisory) {
        access_tone = QuarantineTone::Advisory;
    }
    match severity(access_tone).cmp(&severity(files_tone)) {
        std::cmp::Ordering::Greater => (access.to_owned(), access_tone),
        std::cmp::Ordering::Less => (files.to_owned(), files_tone),
        std::cmp::Ordering::Equal if files_tone == QuarantineTone::Good => {
            (access.to_owned(), access_tone)
        }
        std::cmp::Ordering::Equal => (format!("{access} · {files}"), access_tone),
    }
}

/// What the card's title names for an external repository's review: the
/// repository and the whole name of the commit an approval would record, so
/// the person can compare it with what they expect before approving.
pub(super) fn asset_title(asset: &AssetRepositoryFactSheet) -> String {
    panel_format(
        "quarantine.asset.title",
        &[
            ("name", &shown(&asset.repository)),
            ("commit", &shown(&asset.candidate_commit)),
        ],
    )
}

fn escalation_count(asset: &AssetRepositoryFactSheet) -> usize {
    asset
        .capability_diff
        .as_ref()
        .map_or(0, |diff| diff.escalations.values().map(Vec::len).sum())
}

fn counted(key: &str, count: usize) -> String {
    plural(key, count as u64, &[("count", &count.to_string())])
}

/// The facts line's parts before and after the changed-file facts every
/// review shares: what the repository holds, then what wants a look.
pub(super) fn asset_fact_parts(asset: &AssetRepositoryFactSheet) -> (Vec<String>, Vec<String>) {
    let profile = &asset.risk_profile;
    let leading = vec![
        counted("quarantine.asset.facts.apps", profile.apps.len()),
        counted("quarantine.asset.facts.themes", profile.themes.len()),
    ];
    let mut trailing = Vec::new();
    if let Some(diff) = &asset.capability_diff {
        let escalations = escalation_count(asset);
        let programs = diff.changed_programs.len();
        if escalations > 0 {
            trailing.push(counted("quarantine.asset.facts.escalations", escalations));
        } else if programs == 0 && !diff.programs_uncompared {
            trailing.push(panel_text("quarantine.asset.facts.no_escalations").to_owned());
        }
        if programs > 0 {
            trailing.push(counted("quarantine.asset.facts.new_programs", programs));
        } else if diff.programs_uncompared {
            trailing.push(counted(
                "quarantine.asset.facts.programs",
                profile.theme_modules.len(),
            ));
        }
    } else if !profile.theme_modules.is_empty() {
        trailing.push(counted(
            "quarantine.asset.facts.programs",
            profile.theme_modules.len(),
        ));
    }
    if !asset.build_traps.is_empty() {
        trailing.push(counted(
            "quarantine.asset.facts.traps",
            asset.build_traps.len(),
        ));
    }
    if !profile.problems.is_empty() {
        trailing.push(counted(
            "quarantine.asset.facts.problems",
            profile.problems.len(),
        ));
    }
    (leading, trailing)
}

/// Whether SeedDesk refuses to build a commit holding this trap, rather
/// than ignoring or hiding the file.
fn trap_refuses(kind: AssetRepoBuildTrapKind) -> bool {
    matches!(
        kind,
        AssetRepoBuildTrapKind::CargoSymlink
            | AssetRepoBuildTrapKind::DependencyPolicyOptOut
            | AssetRepoBuildTrapKind::GitLfsSource
    )
}

fn trap_label(kind: AssetRepoBuildTrapKind) -> &'static str {
    panel_text(match kind {
        AssetRepoBuildTrapKind::ForeignMakefile => "quarantine.asset.trap.makefile",
        AssetRepoBuildTrapKind::ForeignTestJobDefinitions => "quarantine.asset.trap.test_jobs",
        AssetRepoBuildTrapKind::CargoConfig => "quarantine.asset.trap.cargo_config",
        AssetRepoBuildTrapKind::CargoSymlink => "quarantine.asset.trap.cargo_symlink",
        AssetRepoBuildTrapKind::DependencyPolicyOptOut => "quarantine.asset.trap.dependency_policy",
        AssetRepoBuildTrapKind::GitLfsContent => "quarantine.asset.trap.lfs_content",
        AssetRepoBuildTrapKind::GitLfsSource => "quarantine.asset.trap.lfs_source",
    })
}

fn trap_line(trap: &AssetRepoBuildTrap) -> (String, Option<String>) {
    path_and_reason(&trap.path, trap_label(trap.kind))
}

fn hid_device(device: &HidDeviceCapability) -> String {
    format!("{:04x}:{:04x}", device.vendor, device.product)
}

fn listed(values: &[String]) -> String {
    shown(&values.join(", "))
}

fn capability_fact_text(fact: &CapabilityFact) -> String {
    match fact {
        CapabilityFact::NetworkNone => panel_text("quarantine.asset.fact.network_none").to_owned(),
        CapabilityFact::NetworkDomains(domains) => panel_format(
            "quarantine.asset.fact.network_domains",
            &[("domains", &listed(domains))],
        ),
        CapabilityFact::NetworkInternet => {
            panel_text("quarantine.asset.fact.network_internet").to_owned()
        }
        CapabilityFact::Background => panel_text("quarantine.asset.fact.background").to_owned(),
        CapabilityFact::Noninteractive => {
            panel_text("quarantine.asset.fact.noninteractive").to_owned()
        }
        CapabilityFact::Midi => panel_text("quarantine.asset.fact.midi").to_owned(),
        CapabilityFact::Recording => panel_text("quarantine.asset.fact.recording").to_owned(),
        CapabilityFact::InspectDesktop => {
            panel_text("quarantine.asset.fact.inspect_desktop").to_owned()
        }
        CapabilityFact::ControlDesktop => {
            panel_text("quarantine.asset.fact.control_desktop").to_owned()
        }
        CapabilityFact::Tray => panel_text("quarantine.asset.fact.tray").to_owned(),
        CapabilityFact::Hid { vendor, product } => panel_format(
            "quarantine.asset.fact.hid",
            &[(
                "device",
                &hid_device(&HidDeviceCapability {
                    vendor: *vendor,
                    product: *product,
                }),
            )],
        ),
        CapabilityFact::MutatorAttention => {
            panel_text("quarantine.asset.fact.mutator_attention").to_owned()
        }
        CapabilityFact::Keyring => panel_text("quarantine.asset.fact.keyring").to_owned(),
        CapabilityFact::AppIpc(channel) => panel_format(
            "quarantine.asset.fact.app_ipc",
            &[("channel", &shown(channel))],
        ),
        CapabilityFact::HostAccess => panel_text("quarantine.asset.fact.host_access").to_owned(),
    }
}

fn escalation_text(escalation: &CapabilityEscalation) -> String {
    match escalation {
        CapabilityEscalation::NetworkNoneToDomains(domains) => panel_format(
            "quarantine.asset.escalation.network_none_to_domains",
            &[("domains", &listed(domains))],
        ),
        CapabilityEscalation::NetworkDomainsAdded(domains) => panel_format(
            "quarantine.asset.escalation.network_domains_added",
            &[("domains", &listed(domains))],
        ),
        CapabilityEscalation::NetworkDomainsToInternet => {
            panel_text("quarantine.asset.escalation.network_domains_to_internet").to_owned()
        }
        CapabilityEscalation::NetworkNoneToInternet => {
            panel_text("quarantine.asset.escalation.network_none_to_internet").to_owned()
        }
        CapabilityEscalation::BackgroundAdded => {
            panel_text("quarantine.asset.escalation.background").to_owned()
        }
        CapabilityEscalation::NoninteractiveAdded => {
            panel_text("quarantine.asset.escalation.noninteractive").to_owned()
        }
        CapabilityEscalation::MidiAdded => {
            panel_text("quarantine.asset.escalation.midi").to_owned()
        }
        CapabilityEscalation::RecordingAdded => {
            panel_text("quarantine.asset.escalation.recording").to_owned()
        }
        CapabilityEscalation::InspectDesktopAdded => {
            panel_text("quarantine.asset.escalation.inspect_desktop").to_owned()
        }
        CapabilityEscalation::ControlDesktopAdded => {
            panel_text("quarantine.asset.escalation.control_desktop").to_owned()
        }
        CapabilityEscalation::TrayAdded => {
            panel_text("quarantine.asset.escalation.tray").to_owned()
        }
        CapabilityEscalation::HidDeviceAdded(device) => panel_format(
            "quarantine.asset.escalation.hid",
            &[("device", &hid_device(device))],
        ),
        CapabilityEscalation::MutatorAttentionAdded => {
            panel_text("quarantine.asset.escalation.mutator_attention").to_owned()
        }
        CapabilityEscalation::KeyringAdded => {
            panel_text("quarantine.asset.escalation.keyring").to_owned()
        }
        CapabilityEscalation::AppIpcAdded(channel) => panel_format(
            "quarantine.asset.escalation.app_ipc",
            &[("channel", &shown(channel))],
        ),
        CapabilityEscalation::HostAccessAdded => {
            panel_text("quarantine.asset.escalation.host_access").to_owned()
        }
    }
}

fn escalation_is_alarm(escalation: &CapabilityEscalation) -> bool {
    matches!(
        escalation,
        CapabilityEscalation::HostAccessAdded | CapabilityEscalation::ControlDesktopAdded
    )
}

fn named_with_more<'a>(values: impl ExactSizeIterator<Item = &'a str>) -> String {
    let count = values.len();
    let mut named = values
        .take(OMITTED_NAMED)
        .map(shown)
        .collect::<Vec<_>>()
        .join(", ");
    if count > OMITTED_NAMED {
        named.push_str(&format!(
            ", {}",
            counted("quarantine.more", count - OMITTED_NAMED)
        ));
    }
    named
}

/// Read only explicit requests attached to a theme in the inspected commit.
/// An effect or a program by itself is never a request for screen access.
fn theme_request<'a>(
    profile: &'a RepositoryRiskProfile,
    theme: &str,
) -> Option<&'a ThemePermissions> {
    if !seeddesk_asset_repositories::assets::valid_theme_id(theme) {
        return None;
    }
    profile
        .theme_permissions
        .get(theme)
        .filter(|request| !request.0.is_empty())
}

fn permission_label(permission: ThemePermission) -> &'static str {
    panel_text(match permission {
        ThemePermission::RunModule => "quarantine.asset.requests.program",
        ThemePermission::DrawOverlay => "quarantine.asset.requests.overlay",
        ThemePermission::ReadScreen => "quarantine.asset.requests.screen",
        ThemePermission::ReadPointer => "quarantine.asset.requests.pointer",
        ThemePermission::ReactToWindows => "quarantine.asset.requests.react_to_windows",
        ThemePermission::DeformWindows => "quarantine.asset.requests.deform_windows",
        ThemePermission::LinkControls => "quarantine.asset.requests.link_controls",
    })
}

/// The host's warning bands about an external repository, most severe
/// first, each naming a concrete example.
pub(super) fn asset_banners(asset: &AssetRepositoryFactSheet) -> Vec<QuarantineBanner> {
    let mut banners = Vec::new();
    let profile = &asset.risk_profile;
    if profile.highest_risk == RiskLevel::UnconfinedHost {
        let unconfined: Vec<&str> = profile
            .apps
            .values()
            .filter(|app| app.risk_level == RiskLevel::UnconfinedHost)
            .map(|app| app.id.as_str())
            .collect();
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Alarm,
            headline: counted(
                "quarantine.asset.banner.unconfined",
                unconfined.len().max(1),
            ),
            specific: Some(named_with_more(unconfined.into_iter())),
            names: Vec::new(),
            in_full: Vec::new(),
        });
    }
    let control_desktop: Vec<&str> = profile
        .apps
        .values()
        .filter(|app| app.capabilities.control_desktop)
        .map(|app| app.id.as_str())
        .collect();
    if !control_desktop.is_empty() {
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Alarm,
            headline: counted(
                "quarantine.asset.banner.control_desktop",
                control_desktop.len(),
            ),
            specific: Some(named_with_more(control_desktop.into_iter())),
            names: Vec::new(),
            in_full: vec![panel_text("quarantine.asset.banner.control_desktop.about").to_owned()],
        });
    }
    if let Some(diff) = &asset.capability_diff {
        let all: Vec<(&str, &CapabilityEscalation)> = diff
            .escalations
            .iter()
            .flat_map(|(app, escalations)| {
                escalations
                    .iter()
                    .map(move |escalation| (app.as_str(), escalation))
            })
            .collect();
        let alarm = all
            .iter()
            .find(|(_, escalation)| escalation_is_alarm(escalation));
        if let Some((app, escalation)) = alarm.or(all.first()) {
            banners.push(QuarantineBanner {
                tone: if alarm.is_some() {
                    QuarantineTone::Alarm
                } else {
                    QuarantineTone::Advisory
                },
                headline: counted("quarantine.asset.banner.escalations", all.len()),
                specific: Some(format!("{}: {}", shown(app), escalation_text(escalation))),
                names: Vec::new(),
                in_full: Vec::new(),
            });
        }
    }
    if !profile.theme_modules.is_empty() {
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Advisory,
            headline: counted(
                "quarantine.asset.banner.programs",
                profile.theme_modules.len(),
            ),
            specific: None,
            names: profile
                .theme_modules
                .keys()
                .map(|theme| shown(theme))
                .collect(),
            // Approving is one press on this card, whether or not its details
            // were opened.
            in_full: vec![panel_text("quarantine.asset.programs.about").to_owned()],
        });
    } else if profile
        .themes
        .iter()
        .any(|id| theme_request(profile, id).is_some())
    {
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Plain,
            headline: panel_text("quarantine.asset.requests.title").to_owned(),
            specific: None,
            names: Vec::new(),
            in_full: vec![panel_text("quarantine.asset.requests").to_owned()],
        });
    }
    if asset
        .capability_diff
        .as_ref()
        .is_some_and(|diff| diff.programs_uncompared)
    {
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Advisory,
            headline: panel_text("quarantine.asset.banner.programs_unreadable").to_owned(),
            specific: None,
            names: Vec::new(),
            in_full: vec![panel_text("quarantine.asset.programs.unreadable").to_owned()],
        });
    }
    let refused: Vec<&AssetRepoBuildTrap> = asset
        .build_traps
        .iter()
        .filter(|trap| trap_refuses(trap.kind))
        .collect();
    if let Some(first) = refused.first() {
        let (specific, path) = trap_line(first);
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Alarm,
            headline: counted("quarantine.asset.banner.traps_refused", refused.len()),
            specific: Some(specific),
            names: Vec::new(),
            in_full: path.into_iter().collect(),
        });
    } else if let Some(first) = asset.build_traps.first() {
        let (specific, path) = trap_line(first);
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Advisory,
            headline: counted("quarantine.asset.banner.traps", asset.build_traps.len()),
            specific: Some(specific),
            names: Vec::new(),
            in_full: path.into_iter().collect(),
        });
    }
    if let Some(first) = profile.problems.first() {
        let (specific, path) =
            path_and_reason(&first.directory.to_string_lossy(), &shown(&first.message));
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Advisory,
            headline: counted("quarantine.asset.banner.problems", profile.problems.len()),
            specific: Some(specific),
            names: Vec::new(),
            in_full: path.into_iter().collect(),
        });
    }
    banners
}

pub(super) fn asset_identity_details(
    asset: &AssetRepositoryFactSheet,
    sheet: &PrFactSheet,
    lines: &mut Vec<QuarantineDetail>,
) {
    use QuarantineTone::{Dim, Plain};
    lines.push(detail(Plain, 1, shown(&asset.repository)));
    if !sheet.pr_metadata.title.trim().is_empty() {
        lines.push(detail(
            Dim,
            1,
            panel_text("quarantine.asset.details.subject"),
        ));
        lines.push(detail(Dim, 2, shown(&sheet.pr_metadata.title)));
    }
    if !sheet.pr_metadata.author.is_empty() {
        lines.push(detail(Dim, 1, panel_text("quarantine.details.author")));
        lines.push(detail(Dim, 2, shown(&sheet.pr_metadata.author)));
    }
    lines.push(detail(
        Dim,
        1,
        format!(
            "{} {}",
            panel_text("quarantine.details.head"),
            shown(&asset.candidate_commit)
        ),
    ));
    lines.push(match &asset.base_commit {
        Some(base) => detail(
            Dim,
            1,
            format!(
                "{} {}",
                panel_text("quarantine.asset.details.approved"),
                shown(base)
            ),
        ),
        None => detail(Dim, 1, panel_text("quarantine.asset.details.initial")),
    });
}

pub(super) fn asset_evidence_details(
    asset: &AssetRepositoryFactSheet,
    lines: &mut Vec<QuarantineDetail>,
) {
    use QuarantineTone::{Alarm, Caution, Dim, Heading, Plain};
    let profile = &asset.risk_profile;
    let tone_of = |risk: RiskLevel| match asset_risk_label(risk).1 {
        QuarantineTone::Alarm => Alarm,
        QuarantineTone::Advisory | QuarantineTone::Caution => Caution,
        _ => Plain,
    };
    let (highest_label, highest_tone) = if profile.highest_risk != RiskLevel::UnconfinedHost
        && profile
            .apps
            .values()
            .any(|app| app.capabilities.control_desktop)
    {
        (panel_text("quarantine.asset.risk.control_desktop"), Alarm)
    } else {
        (
            asset_risk_label(profile.highest_risk).0,
            tone_of(profile.highest_risk),
        )
    };
    lines.push(detail(
        highest_tone,
        1,
        format!(
            "{} {}",
            panel_text("quarantine.asset.details.highest"),
            highest_label
        ),
    ));
    lines.push(detail(
        Heading,
        0,
        counted("quarantine.asset.details.apps", profile.apps.len()),
    ));
    if profile.apps.is_empty() {
        lines.push(detail(
            Dim,
            1,
            panel_text("quarantine.asset.details.no_apps"),
        ));
    } else {
        lines.push(detail(
            Plain,
            1,
            panel_text("quarantine.asset.details.limits"),
        ));
    }
    for app in profile.apps.values() {
        let (app_label, app_tone) =
            if app.risk_level != RiskLevel::UnconfinedHost && app.capabilities.control_desktop {
                (panel_text("quarantine.asset.risk.control_desktop"), Alarm)
            } else {
                (asset_risk_label(app.risk_level).0, tone_of(app.risk_level))
            };
        lines.push(detail(
            app_tone,
            1,
            format!("{} — {app_label}", shown(&app.id)),
        ));
        if !app.title.is_empty()
            && !seeddesk_asset_repositories::capabilities::title_is_identifier(&app.title, &app.id)
        {
            lines.push(detail(
                Dim,
                2,
                panel_text("quarantine.asset.details.app_title"),
            ));
            lines.push(detail(Plain, 3, shown(&app.title)));
        }
        for fact in &app.facts {
            let tone = match fact {
                CapabilityFact::HostAccess | CapabilityFact::ControlDesktop => Alarm,
                CapabilityFact::NetworkNone => Dim,
                _ => Plain,
            };
            lines.push(detail(tone, 2, capability_fact_text(fact)));
        }
        // An app that may operate the person's other apps sends through them
        // whatever its own network is.
        if app.capabilities.control_desktop
            && seeddesk_asset_repositories::channel_peers::held_from_internet(&app.capabilities)
        {
            lines.push(detail(
                Caution,
                2,
                panel_text("quarantine.asset.fact.control_network"),
            ));
        }
        let mut channels = asset
            .channel_peers
            .iter()
            .filter(|peer| peer.app == app.id)
            .map(|peer| peer.channel.as_str())
            .collect::<Vec<_>>();
        channels.dedup();
        for channel in channels {
            let apps = asset
                .channel_peers
                .iter()
                .filter(|peer| peer.app == app.id && peer.channel == channel)
                .map(|peer| peer.peer.as_str())
                .collect::<Vec<_>>();
            lines.push(detail(
                Caution,
                2,
                panel_format(
                    "quarantine.asset.fact.channel_peer",
                    &[
                        ("channel", &shown(channel)),
                        ("apps", &named_with_more(apps.into_iter())),
                    ],
                ),
            ));
        }
    }
    if !profile.themes.is_empty() {
        lines.push(detail(
            Heading,
            0,
            counted("quarantine.asset.details.themes", profile.themes.len()),
        ));
        for theme in &profile.themes {
            match profile.theme_modules.get(theme) {
                None => lines.push(detail(Plain, 1, shown(theme))),
                Some(module) => {
                    lines.push(detail(
                        Caution,
                        1,
                        panel_format(
                            "quarantine.asset.details.program",
                            &[("theme", &shown(theme))],
                        ),
                    ));
                    lines.push(detail(
                        Dim,
                        2,
                        panel_format(
                            "quarantine.asset.details.program.digest",
                            &[("digest", module)],
                        ),
                    ));
                }
            }
            if let Some(request) = theme_request(profile, theme) {
                for &permission in &request.0 {
                    lines.push(detail(Plain, 2, permission_label(permission)));
                }
            }
        }
    }
    if let Some(diff) = &asset.capability_diff {
        lines.push(detail(
            Heading,
            0,
            panel_text("quarantine.asset.details.changes"),
        ));
        let before = lines.len();
        for (key, values, tone) in [
            (
                "quarantine.asset.details.added_app",
                &diff.added_apps,
                Caution,
            ),
            (
                "quarantine.asset.details.removed_app",
                &diff.removed_apps,
                Dim,
            ),
            (
                "quarantine.asset.details.added_theme",
                &diff.added_themes,
                Caution,
            ),
            (
                "quarantine.asset.details.removed_theme",
                &diff.removed_themes,
                Dim,
            ),
            (
                "quarantine.asset.details.changed_program",
                &diff.changed_programs,
                Caution,
            ),
        ] {
            for value in values {
                lines.push(detail(
                    tone,
                    1,
                    format!("{} {}", panel_text(key), shown(value)),
                ));
            }
        }
        for (app, escalations) in &diff.escalations {
            for escalation in escalations {
                lines.push(detail(
                    if escalation_is_alarm(escalation) {
                        Alarm
                    } else {
                        Caution
                    },
                    1,
                    format!("{}: {}", shown(app), escalation_text(escalation)),
                ));
            }
        }
        if lines.len() == before {
            lines.push(detail(
                Plain,
                1,
                panel_text("quarantine.asset.details.no_changes"),
            ));
        }
    }
    if !asset.build_traps.is_empty() {
        lines.push(detail(
            Heading,
            0,
            counted("quarantine.asset.details.traps", asset.build_traps.len()),
        ));
        for trap in &asset.build_traps {
            let tone = if trap_refuses(trap.kind) {
                Alarm
            } else {
                Caution
            };
            let (line, separate) = trap_line(trap);
            lines.push(detail(tone, 1, line));
            if let Some(separate) = separate {
                lines.push(detail(Plain, 2, separate));
            }
        }
    }
    if !profile.problems.is_empty() {
        lines.push(detail(
            Heading,
            0,
            counted("quarantine.asset.details.problems", profile.problems.len()),
        ));
        for problem in &profile.problems {
            lines.push(detail(
                Caution,
                1,
                shown(&problem.directory.to_string_lossy()),
            ));
            lines.push(detail(Dim, 2, shown(&problem.message)));
        }
    }
    if !asset.crate_inventories.is_empty() {
        lines.push(detail(
            Heading,
            0,
            panel_text("quarantine.asset.details.crates"),
        ));
        for inventory in &asset.crate_inventories {
            lines.push(detail(
                Plain,
                1,
                plural(
                    "quarantine.asset.details.crates.app",
                    inventory.total_crates_io as u64,
                    &[
                        ("app", &shown(&inventory.app_id)),
                        ("count", &inventory.total_crates_io.to_string()),
                    ],
                ),
            ));
            if !inventory.added_or_updated_crates.is_empty() {
                lines.push(detail(
                    Caution,
                    2,
                    panel_text("quarantine.asset.details.crates.changed"),
                ));
                for name in &inventory.added_or_updated_crates {
                    lines.push(detail(Plain, 3, shown(name)));
                }
            }
        }
    }
    if !asset.theme_files.is_empty() {
        lines.push(detail(
            Heading,
            0,
            counted(
                "quarantine.asset.details.theme_files",
                asset.theme_files.len(),
            ),
        ));
        for path in &asset.theme_files {
            lines.push(detail(Dim, 1, shown(path)));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frontend::quarantine::fixtures::fixture_external_fact_sheet;

    /// An app with Control Desktop is said not to be held by its network
    /// setting, unless it has the internet anyway.
    #[test]
    fn an_app_that_controls_the_desktop_is_not_held_by_its_network_setting() {
        let note = panel_text("quarantine.asset.fact.control_network");
        let mut sheet = fixture_external_fact_sheet(RiskLevel::NetworkAccess);
        let mut asset = sheet.asset_repository.take().unwrap();
        let notes = asset.risk_profile.apps.get_mut("notes").unwrap();
        notes.capabilities.control_desktop = true;
        let mut lines = Vec::new();
        asset_evidence_details(&asset, &mut lines);
        let found = lines
            .iter()
            .filter(|line| line.text == note)
            .collect::<Vec<_>>();
        assert_eq!(found.len(), 1, "{lines:?}");
        assert_eq!(found[0].tone, QuarantineTone::Caution);

        let notes = asset.risk_profile.apps.get_mut("notes").unwrap();
        notes.capabilities.network = seeddesk_asset_repositories::NetworkCapability::Internet;
        let mut lines = Vec::new();
        asset_evidence_details(&asset, &mut lines);
        assert!(!lines.iter().any(|line| line.text == note), "{lines:?}");
    }

    /// Guards that `control_desktop` raises an alarm banner and alarm fact/escalation lines,
    /// explains full access through the person's other apps, and retains the network-bypass note
    /// beside it.
    #[test]
    fn control_desktop_warns_as_an_alarm_on_the_quarantine_card() {
        let mut sheet = fixture_external_fact_sheet(RiskLevel::LocalAccess);
        {
            let asset = sheet.asset_repository.as_mut().unwrap();
            let notes = asset.risk_profile.apps.get_mut("notes").unwrap();
            notes.capabilities.control_desktop = true;
            notes.facts.push(CapabilityFact::ControlDesktop);
            asset.capability_diff.as_mut().unwrap().escalations.insert(
                "notes".to_owned(),
                vec![CapabilityEscalation::ControlDesktopAdded],
            );
        }
        let asset = sheet.asset_repository.as_ref().unwrap();

        let (risk_label, risk_tone) = combined_risk(&sheet, asset);
        assert_eq!(risk_tone, QuarantineTone::Alarm);
        assert!(
            risk_label.contains(panel_text("quarantine.asset.risk.control_desktop")),
            "{risk_label}"
        );

        let banners = asset_banners(asset);
        let warning_banner = banners
            .iter()
            .find(|banner| {
                banner
                    .in_full
                    .iter()
                    .any(|line| line == panel_text("quarantine.asset.banner.control_desktop.about"))
            })
            .expect("Control Desktop raises an alarm banner");
        assert_eq!(warning_banner.tone, QuarantineTone::Alarm);
        assert!(warning_banner.specific.as_deref() == Some("notes"));

        let mut lines = Vec::new();
        asset_evidence_details(asset, &mut lines);
        let fact_line = lines
            .iter()
            .find(|line| line.text == panel_text("quarantine.asset.fact.control_desktop"))
            .expect("Control Desktop fact is listed");
        assert_eq!(fact_line.tone, QuarantineTone::Alarm);
        let escalation_line = lines
            .iter()
            .find(|line| {
                line.text
                    .contains(panel_text("quarantine.asset.escalation.control_desktop"))
            })
            .expect("Control Desktop escalation is listed");
        assert_eq!(escalation_line.tone, QuarantineTone::Alarm);
        assert!(
            lines
                .iter()
                .any(|line| line.text == panel_text("quarantine.asset.fact.control_network")),
            "the network-setting note stays beside the Control Desktop warning"
        );
    }

    /// A commit whose theme brings a program says so in the pill, the facts,
    /// a band and the details, whether it is a first review or an update, and
    /// one without says nothing of programs.
    #[test]
    fn a_theme_program_is_named_wherever_the_card_sums_the_commit_up() {
        let mut sheet = fixture_external_fact_sheet(RiskLevel::NetworkAccess);
        let mut asset = sheet.asset_repository.take().unwrap();
        asset.risk_profile.highest_risk = RiskLevel::IsolatedOffline;
        asset.risk_profile.apps.clear();
        asset.risk_profile.problems.clear();
        asset.build_traps.clear();
        asset.capability_diff.as_mut().unwrap().escalations.clear();
        let said = |asset: &AssetRepositoryFactSheet| {
            let mut lines = Vec::new();
            asset_evidence_details(asset, &mut lines);
            let facts = asset_fact_parts(asset).1;
            let banners: Vec<String> = asset_banners(asset)
                .into_iter()
                .flat_map(|banner| {
                    [banner.headline]
                        .into_iter()
                        .chain(banner.specific)
                        .chain(banner.names)
                        .chain(banner.in_full)
                })
                .collect();
            let details: Vec<String> = lines.into_iter().map(|line| line.text).collect();
            (facts, banners, details)
        };
        let (facts, banners, details) = said(&asset);
        assert_eq!(facts, ["no new app permissions"]);
        assert!(banners.is_empty(), "{banners:?}");
        assert!(!details.iter().any(|line| line.contains("program")));

        // More than any line naming a few would name.
        let digest = "d".repeat(64);
        let named = ["dawn", "dusk", "noon", "rain", "snow"];
        for theme in named {
            let modules = &mut asset.risk_profile.theme_modules;
            modules.insert(theme.to_owned(), digest.clone());
        }
        asset.risk_profile.themes = named.map(str::to_owned).to_vec();
        asset.capability_diff.as_mut().unwrap().changed_programs = vec!["dusk".to_owned()];
        let (facts, banners, details) = said(&asset);
        assert_eq!(facts, ["1 new or changed theme program"]);
        assert_eq!(
            banners,
            [
                "5 themes bring a small program",
                "dawn",
                "dusk",
                "noon",
                "rain",
                "snow",
                "Approving this commit grants no theme permissions. In Settings, choose whether to run each program and what its theme can access. It runs in a sandbox. It cannot reach your files, the network or what you type.",
            ]
        );
        for line in [
            "dusk — brings a small program".to_owned(),
            format!("Its SHA-256: {digest}"),
            "New or changed program in theme: dusk".to_owned(),
        ] {
            assert!(details.contains(&line), "{line}: {details:?}");
        }
        let (pill, tone) = combined_risk(
            &PrFactSheet {
                overall_risk_tier: crate::quarantine::OverallRiskTier::OrdinaryUserSpace,
                ..sheet.clone()
            },
            &asset,
        );
        assert!(pill.contains("with a theme's program"), "{pill}");
        assert!(severity(tone) >= severity(QuarantineTone::Caution));

        // Programs nothing could be compared with are not called new.
        let diff = asset.capability_diff.as_mut().unwrap();
        diff.changed_programs.clear();
        diff.programs_uncompared = true;
        let (facts, banners, details) = said(&asset);
        assert_eq!(facts, ["5 themes with a program"]);
        assert!(!details
            .iter()
            .any(|line| line.contains("New or changed program")));
        let unreadable = banners
            .iter()
            .position(|line| {
                line == "SeedDesk could not read the list of theme programs in earlier reviews"
            })
            .expect("its band");
        assert!(banners[unreadable + 1]
            .contains("Move ~/.config/seeddesk/app-repository-theme-modules.json"));

        // A first review has nothing to compare with.
        asset.capability_diff = None;
        let (facts, banners, _) = said(&asset);
        assert_eq!(facts, ["5 themes with a program"]);
        assert_eq!(banners.len(), 7);
    }
}

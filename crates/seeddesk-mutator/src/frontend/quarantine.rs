//! Quarantine chats review untrusted code: controls that act outside the sealed cell (try, merge,
//! land, desktop steering) are withheld centrally here rather than per-control. Card facts come
//! solely from the host's `QuarantineSnapshotWire`, never from the conversation.

use super::*;
use crate::host::wire::QuarantineSnapshotWire;
use crate::quarantine::{quarantine_warning_count, QuarantineWarningCounts};
use crate::store::{QuarantineRecord, QuarantineRole, QuarantineState};

mod approval;
mod asset_repository;
mod dialog;
pub(crate) use approval::{approval_request, QuarantineApprovalState};
pub(crate) use dialog::*;
#[cfg(test)]
pub(crate) mod fixtures;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum QuarantineIdentity<'a> {
    Verified(&'a QuarantineRecord),
    /// A chat with a Quarantine record that could not be verified. It is
    /// locked exactly as a verified one is, and says so.
    Unreadable,
}

impl<'a> QuarantineIdentity<'a> {
    pub(crate) fn role(self) -> Option<QuarantineRole> {
        match self {
            Self::Verified(record) => Some(record.role),
            Self::Unreadable => None,
        }
    }

    pub(crate) fn record(self) -> Option<&'a QuarantineRecord> {
        match self {
            Self::Verified(record) => Some(record),
            Self::Unreadable => None,
        }
    }
}

pub(crate) fn quarantine_role_label(role: Option<QuarantineRole>) -> &'static str {
    crate::ui::view::panels_localization::text(match role {
        Some(QuarantineRole::CodeReview) => "quarantine.role.code_review",
        Some(QuarantineRole::AdversarialSecurity) => "quarantine.role.security",
        Some(QuarantineRole::Freeform) => "quarantine.role.freeform",
        None => "quarantine.role.unverified",
    })
}

impl ChatEntry {
    /// This chat's Quarantine standing, from its permanent record, or `None`
    /// for an ordinary chat. A host snapshot saying the record is unreadable
    /// locks the chat too, whatever the listing read.
    pub(crate) fn quarantine(&self) -> Option<QuarantineIdentity<'_>> {
        if self
            .shared
            .quarantine
            .as_ref()
            .is_some_and(|snapshot| snapshot.unreadable)
        {
            return Some(QuarantineIdentity::Unreadable);
        }
        match &self.chat.quarantine {
            QuarantineState::Absent => {
                self.shared
                    .quarantine
                    .as_ref()
                    .map(|snapshot| match &snapshot.record {
                        Some(record) => QuarantineIdentity::Verified(record),
                        None => QuarantineIdentity::Unreadable,
                    })
            }
            QuarantineState::Unreadable => Some(QuarantineIdentity::Unreadable),
            QuarantineState::Quarantine(record) => Some(QuarantineIdentity::Verified(record)),
        }
    }

    pub(crate) fn is_quarantined(&self) -> bool {
        self.quarantine().is_some()
    }

    pub(crate) fn quarantine_snapshot(&self) -> Option<&QuarantineSnapshotWire> {
        self.shared.quarantine.as_ref()
    }

    /// Counts attention items (blocked network/steering attempts, omitted files, unusual content,
    /// and an unverifiable record). Unreadable records increment the count locally even before any
    /// host snapshot arrives.
    pub(crate) fn quarantine_warnings(&self) -> QuarantineWarningCounts {
        let mut counts = self
            .shared
            .quarantine
            .as_ref()
            .map(quarantine_warning_count)
            .unwrap_or_default();
        if matches!(self.quarantine(), Some(QuarantineIdentity::Unreadable)) {
            counts.unreadable = true;
        }
        counts
    }
}

/// Filters Quarantine chat menu items to preserve isolation: omits actions that leak the untrusted
/// conversation to ordinary chats, merge or land, grant desktop/coordinator access, or mix groups,
/// while keeping read marks and archiving.
pub(crate) fn quarantine_keeps_menu_item(item: ChatMenuItem) -> bool {
    match item {
        ChatMenuItem::Duplicate
        | ChatMenuItem::BrowseAsAgent
        | ChatMenuItem::ToMixed
        | ChatMenuItem::Merge(_)
        | ChatMenuItem::MergeParent
        | ChatMenuItem::ReturnToCoordinator
        | ChatMenuItem::Group
        | ChatMenuItem::Ungroup
        | ChatMenuItem::Priority(_)
        | ChatMenuItem::Queue(_)
        | ChatMenuItem::AutoMerge(_)
        | ChatMenuItem::KeepWorktree(_) => false,
        ChatMenuItem::Rename
        | ChatMenuItem::Archive(_)
        | ChatMenuItem::Done(_)
        | ChatMenuItem::Excuse
        | ChatMenuItem::ExcuseFor(_)
        | ChatMenuItem::Count
        | ChatMenuItem::CopyText => true,
    }
}

impl Mutator {
    pub(crate) fn active_chat_is_quarantined(&self) -> bool {
        self.active_entry().is_some_and(ChatEntry::is_quarantined)
    }

    /// Whether the header offers Take Over for the open chat. A Quarantine
    /// chat's agent never controls the person's windows.
    pub(crate) fn takeover_is_offered(&self) -> bool {
        !self.active_chat_is_quarantined()
    }
}

use crate::quarantine::{
    sanitize_finding_text, AnomalyKind, OverallRiskTier, PrFactSheet, SecurityApiCategory,
    SteeringFindingKind, TrustZone,
};
use crate::store::QuarantineSource;
use crate::ui::view::panels_localization::{plural, text as panel_text};
use crate::ui::view::quarantine::{
    quarantine_card_layout, quarantine_detail_rows, QuarantineBanner, QuarantineCardLayout,
    QuarantineCardModel, QuarantineDetail, QuarantineTone,
};
use std::rc::Rc;

/// How many characters of one untrusted value the card shows, escaped. The
/// card is for reading at a glance; the bundle keeps everything.
const CARD_VALUE_CHARS: usize = 512;
/// How many changed files the omitted-files band names before it counts the
/// rest; the details name every one.
const OMITTED_NAMED: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct QuarantineDetailsView {
    pub(crate) expanded: bool,
    pub(crate) scroll: usize,
}

/// What a card was built from. Anything not named here that the card reads
/// changes only with one of these.
#[derive(Clone, Debug, PartialEq)]
struct QuarantineCardKey {
    identity: String,
    host_revision: u64,
    snapshot: bool,
    listed: u8,
    expanded: bool,
    sidebar: i32,
    width: u32,
    sizes: (u32, u32, u32),
    language: String,
    approval: Option<QuarantineApprovalState>,
}

pub(crate) struct QuarantineCardCache {
    key: QuarantineCardKey,
    model: Rc<QuarantineCardModel>,
    rows: Rc<Vec<(QuarantineTone, u8, String)>>,
}

/// An untrusted value as the card shows it: bounded, with every hidden,
/// direction-changing or control character written out as a visible escape.
fn shown(raw: &str) -> String {
    sanitize_finding_text(raw, CARD_VALUE_CHARS)
}

fn quoted(raw: &str) -> String {
    format!("“{}”", shown(raw))
}

fn located(location: &str, line: Option<usize>) -> String {
    match line {
        Some(line) => format!(
            "{}, {} {line}",
            shown(location),
            panel_text("quarantine.line")
        ),
        None => shown(location),
    }
}

pub(crate) fn risk_label(tier: OverallRiskTier) -> (&'static str, QuarantineTone) {
    match tier {
        OverallRiskTier::RootCode => (panel_text("quarantine.risk.root"), QuarantineTone::Alarm),
        OverallRiskTier::ControlPlaneOrBuild => (
            panel_text("quarantine.risk.control_plane"),
            QuarantineTone::Alarm,
        ),
        OverallRiskTier::SecurityApiOrAnomaly => (
            panel_text("quarantine.risk.security_api"),
            QuarantineTone::Advisory,
        ),
        OverallRiskTier::OrdinaryUserSpace => {
            (panel_text("quarantine.risk.ordinary"), QuarantineTone::Good)
        }
    }
}

pub(crate) fn zone_label(zone: TrustZone) -> &'static str {
    panel_text(match zone {
        TrustZone::RootCode => "quarantine.zone.root",
        TrustZone::BuildSchedulerSupplyChain => "quarantine.zone.build",
        TrustZone::AgentControlPlane => "quarantine.zone.agents",
        TrustZone::SecuritySensitiveApi => "quarantine.zone.security_api",
        TrustZone::OrdinaryUserSpace => "quarantine.zone.ordinary",
    })
}

pub(crate) fn anomaly_label(kind: AnomalyKind) -> &'static str {
    panel_text(match kind {
        AnomalyKind::UnicodeBidi => "quarantine.anomaly.bidi",
        AnomalyKind::UnicodeTag => "quarantine.anomaly.tag",
        AnomalyKind::InvisibleCharacter => "quarantine.anomaly.invisible",
        AnomalyKind::VariationSelector => "quarantine.anomaly.variation",
        AnomalyKind::Symlink => "quarantine.anomaly.symlink",
        AnomalyKind::BinaryFile => "quarantine.anomaly.binary",
        AnomalyKind::ExecutablePermission => "quarantine.anomaly.executable",
        AnomalyKind::ExtremeLineLength => "quarantine.anomaly.long_line",
        AnomalyKind::AgentAutoDiscoveryFile => "quarantine.anomaly.auto_discovery",
    })
}

fn api_label(category: SecurityApiCategory) -> &'static str {
    panel_text(match category {
        SecurityApiCategory::Unsafe => "quarantine.api.unsafe",
        SecurityApiCategory::ProcessExecution => "quarantine.api.process",
        SecurityApiCategory::Libc => "quarantine.api.libc",
        SecurityApiCategory::Network => "quarantine.api.network",
        SecurityApiCategory::SandboxOrPrivilege => "quarantine.api.sandbox",
        SecurityApiCategory::Environment => "quarantine.api.environment",
    })
}

fn is_unicode_anomaly(kind: AnomalyKind) -> bool {
    matches!(
        kind,
        AnomalyKind::UnicodeBidi
            | AnomalyKind::UnicodeTag
            | AnomalyKind::InvisibleCharacter
            | AnomalyKind::VariationSelector
    )
}

pub(crate) fn quarantine_row_model_label(identity: QuarantineIdentity<'_>, model: &str) -> String {
    format!("{} · {model}", quarantine_role_label(identity.role()))
}

fn source_title(record: &QuarantineRecord) -> String {
    match &record.source {
        QuarantineSource::GitHubPullRequest {
            repository, number, ..
        } => format!("PR #{number} · {}", shown(repository)),
        QuarantineSource::ExternalBundle { label } => shown(label),
    }
}

fn detail(tone: QuarantineTone, level: u8, text: impl Into<String>) -> QuarantineDetail {
    QuarantineDetail {
        tone,
        level,
        text: text.into(),
    }
}

fn path_and_reason(path: &str, reason: &str) -> (String, Option<String>) {
    if seeddesk_asset_repositories::capabilities::fits_in_a_sentence(path) {
        (format!("{} — {reason}", shown(path)), None)
    } else {
        (reason.to_owned(), Some(shown(path)))
    }
}

/// Everything the card above `entry`'s conversation says, built from the
/// chat's permanent record and its host's evidence alone.
pub(crate) fn quarantine_card_model(
    entry: &ChatEntry,
    view: QuarantineDetailsView,
) -> Option<QuarantineCardModel> {
    let identity = entry.quarantine()?;
    let snapshot = entry.quarantine_snapshot();
    let counts = entry.quarantine_warnings();
    let record = identity
        .record()
        .or_else(|| snapshot.and_then(|snapshot| snapshot.record.as_ref()));
    let sheet = snapshot
        .and_then(|snapshot| snapshot.fact_sheet.as_ref())
        .filter(|_| !counts.unreadable);
    let role = quarantine_role_label(identity.role());
    let asset = sheet.and_then(|sheet| sheet.asset_repository.as_ref());
    let title = match (record, sheet) {
        _ if counts.unreadable => panel_text("quarantine.title.unverified").to_owned(),
        (_, Some(_)) if asset.is_some() => {
            let named = asset_repository::asset_title(asset.expect("an asset repository"));
            format!("{role} · {named}")
        }
        (Some(record), Some(sheet)) if !sheet.pr_metadata.title.trim().is_empty() => format!(
            "{role} · {}: {}",
            source_title(record),
            shown(&sheet.pr_metadata.title)
        ),
        (Some(record), _) => format!("{role} · {}", source_title(record)),
        (None, _) => role.to_owned(),
    };
    let facts = if counts.unreadable {
        panel_text("quarantine.facts.unreadable").to_owned()
    } else if let Some(sheet) = sheet {
        fact_summary(sheet)
    } else {
        panel_text("quarantine.facts.waiting").to_owned()
    };
    let mut banners = Vec::new();
    if counts.unreadable {
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Alarm,
            headline: panel_text("quarantine.banner.unreadable").to_owned(),
            specific: Some(panel_text("quarantine.banner.unreadable.detail").to_owned()),
            names: Vec::new(),
            in_full: Vec::new(),
        });
    }
    if let Some(log) = snapshot
        .and_then(|snapshot| snapshot.blocked_egress.as_ref())
        .filter(|log| log.blocked_count > 0)
    {
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Alarm,
            headline: plural(
                "quarantine.banner.egress",
                log.blocked_count,
                &[("count", &log.blocked_count.to_string())],
            ),
            specific: log.events.last().map(|event| {
                format!(
                    "{} {}:{} — {}",
                    panel_text("quarantine.banner.latest"),
                    shown(&event.host),
                    event.port,
                    shown(&event.reason)
                )
            }),
            names: Vec::new(),
            in_full: Vec::new(),
        });
    }
    if let Some(asset) = asset {
        banners.extend(asset_repository::asset_banners(asset));
    }
    let summary = snapshot.and_then(|snapshot| snapshot.review_summary.as_ref());
    let findings = summary.map_or(&[][..], |summary| summary.steering_findings.as_slice());
    for (kind, key, tone) in [
        (
            SteeringFindingKind::UnexpectedLocation,
            "quarantine.banner.steering",
            QuarantineTone::Alarm,
        ),
        (
            SteeringFindingKind::InstructionFile,
            "quarantine.banner.instructions",
            QuarantineTone::Advisory,
        ),
    ] {
        let of_kind: Vec<_> = findings
            .iter()
            .filter(|finding| finding.kind == kind)
            .collect();
        if let Some(first) = of_kind.first() {
            banners.push(QuarantineBanner {
                tone,
                headline: plural(
                    key,
                    of_kind.len() as u64,
                    &[("count", &of_kind.len().to_string())],
                ),
                specific: Some(format!(
                    "{}: {}",
                    located(&first.location, first.line),
                    quoted(&first.quote)
                )),
                names: Vec::new(),
                in_full: Vec::new(),
            });
        }
    }
    if let Some(sheet) = sheet {
        let unicode: Vec<_> = sheet
            .anomalies
            .iter()
            .filter(|anomaly| is_unicode_anomaly(anomaly.kind))
            .collect();
        if let Some(first) = unicode.first() {
            banners.push(QuarantineBanner {
                tone: QuarantineTone::Advisory,
                headline: plural(
                    "quarantine.banner.unicode",
                    unicode.len() as u64,
                    &[("count", &unicode.len().to_string())],
                ),
                specific: Some(format!(
                    "{}: {}",
                    located(&first.location, first.line),
                    shown(&first.excerpt)
                )),
                names: Vec::new(),
                in_full: Vec::new(),
            });
        }
    }
    if let Some(summary) = summary.filter(|summary| !summary.omitted_files.is_empty()) {
        let count = summary.omitted_files.len();
        let mut named = summary
            .omitted_files
            .iter()
            .take(OMITTED_NAMED)
            .map(|path| shown(path))
            .collect::<Vec<_>>()
            .join(", ");
        if count > OMITTED_NAMED {
            named.push_str(&format!(
                ", {}",
                plural(
                    "quarantine.more",
                    (count - OMITTED_NAMED) as u64,
                    &[("count", &(count - OMITTED_NAMED).to_string())],
                )
            ));
        }
        banners.push(QuarantineBanner {
            tone: QuarantineTone::Advisory,
            headline: plural(
                "quarantine.banner.omitted",
                count as u64,
                &[("count", &count.to_string())],
            ),
            specific: Some(named),
            names: Vec::new(),
            in_full: Vec::new(),
        });
    }
    // What must be read before approving stands right above the press.
    banners.sort_by_key(|banner| !banner.in_full.is_empty());
    let read_note = (!counts.unreadable && asset.is_some()).then(|| {
        (
            panel_text("quarantine.asset.read_only").to_owned(),
            QuarantineTone::Dim,
        )
    });
    let details = if view.expanded {
        quarantine_details(record, sheet, snapshot, counts.unreadable)
    } else {
        Vec::new()
    };
    Some(QuarantineCardModel {
        badge: panel_text("quarantine.badge").to_uppercase(),
        title,
        risk: sheet.map(|sheet| match &sheet.asset_repository {
            Some(asset) => asset_repository::combined_risk(sheet, asset),
            None => {
                let (label, tone) = risk_label(sheet.overall_risk_tier);
                (label.to_owned(), tone)
            }
        }),
        facts,
        read_note,
        banners,
        approve: approval_request(entry).map(|request| approval::approve_model(&request, None)),
        details,
        toggle: panel_text(if view.expanded {
            "quarantine.details.hide"
        } else {
            "quarantine.details.show"
        })
        .to_owned(),
        expanded: view.expanded,
    })
}

fn fact_summary(sheet: &PrFactSheet) -> String {
    let (leading, trailing) = sheet
        .asset_repository
        .as_ref()
        .map(asset_repository::asset_fact_parts)
        .unwrap_or_default();
    let mut parts = leading;
    parts.push(plural(
        "quarantine.facts.files",
        sheet.changed_files.len() as u64,
        &[("count", &sheet.changed_files.len().to_string())],
    ));
    let zones: BTreeSet<TrustZone> = sheet
        .trust_zone_hits
        .iter()
        .map(|hit| hit.zone)
        .filter(|zone| *zone != TrustZone::OrdinaryUserSpace)
        .collect();
    if !zones.is_empty() {
        parts.push(format!(
            "{} {}",
            panel_text("quarantine.facts.touches"),
            zones
                .into_iter()
                .map(zone_label)
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !sheet.anomalies.is_empty() {
        parts.push(plural(
            "quarantine.facts.anomalies",
            sheet.anomalies.len() as u64,
            &[("count", &sheet.anomalies.len().to_string())],
        ));
    }
    if sheet.security_api_total_matches > 0 {
        parts.push(plural(
            "quarantine.facts.apis",
            sheet.security_api_total_matches as u64,
            &[("count", &sheet.security_api_total_matches.to_string())],
        ));
    }
    parts.extend(trailing);
    parts.join(" · ")
}

fn quarantine_details(
    record: Option<&QuarantineRecord>,
    sheet: Option<&PrFactSheet>,
    snapshot: Option<&QuarantineSnapshotWire>,
    unreadable: bool,
) -> Vec<QuarantineDetail> {
    use QuarantineTone::{Advisory, Alarm, Caution, Dim, Heading, Plain};
    let mut lines = Vec::new();
    if unreadable {
        lines.push(detail(
            Heading,
            0,
            panel_text("quarantine.banner.unreadable"),
        ));
        lines.push(detail(Dim, 1, panel_text("quarantine.details.unreadable")));
        return lines;
    }
    let asset = sheet.and_then(|sheet| sheet.asset_repository.as_ref());
    lines.push(detail(
        Heading,
        0,
        panel_text(if asset.is_some() {
            "quarantine.asset.details.repository"
        } else {
            "quarantine.details.pull_request"
        }),
    ));
    if let (Some(asset), Some(sheet)) = (asset, sheet) {
        asset_repository::asset_identity_details(asset, sheet, &mut lines);
    }
    if let Some(record) = record {
        match &record.source {
            QuarantineSource::GitHubPullRequest {
                repository,
                number,
                url,
                head_sha,
                base_sha,
                ..
            } => {
                let title = sheet.map_or(String::new(), |sheet| shown(&sheet.pr_metadata.title));
                lines.push(detail(
                    Plain,
                    1,
                    format!("#{number} · {}: {title}", shown(repository)),
                ));
                lines.push(detail(
                    Dim,
                    1,
                    format!("{} {}", panel_text("quarantine.details.link"), shown(url)),
                ));
                lines.push(detail(
                    Dim,
                    1,
                    format!("{} {head_sha}", panel_text("quarantine.details.head")),
                ));
                lines.push(detail(
                    Dim,
                    1,
                    format!("{} {base_sha}", panel_text("quarantine.details.base")),
                ));
            }
            QuarantineSource::ExternalBundle { .. } if asset.is_some() => {}
            QuarantineSource::ExternalBundle { label } => {
                lines.push(detail(Plain, 1, shown(label)));
            }
        }
        lines.push(detail(
            Dim,
            1,
            format!(
                "{} {}",
                panel_text("quarantine.details.model"),
                shown(&record.model)
            ),
        ));
    }
    let Some(sheet) = sheet else {
        lines.push(detail(Dim, 1, panel_text("quarantine.facts.waiting")));
        return lines;
    };
    if asset.is_none() && !sheet.pr_metadata.author.is_empty() {
        lines.push(detail(
            Dim,
            1,
            format!(
                "{} {}",
                panel_text("quarantine.details.author"),
                shown(&sheet.pr_metadata.author)
            ),
        ));
    }
    let (risk, tone) = match asset {
        Some(asset) => asset_repository::combined_risk(sheet, asset),
        None => {
            let (risk, tone) = risk_label(sheet.overall_risk_tier);
            (risk.to_owned(), tone)
        }
    };
    lines.push(detail(Heading, 0, panel_text("quarantine.details.risk")));
    lines.push(detail(
        match tone {
            QuarantineTone::Good => Plain,
            QuarantineTone::Alarm if asset.is_some() => Alarm,
            _ => Caution,
        },
        1,
        risk,
    ));
    if let Some(asset) = asset {
        asset_repository::asset_evidence_details(asset, &mut lines);
    }
    let mut zones: BTreeMap<TrustZone, Vec<(&str, bool)>> = BTreeMap::new();
    for hit in &sheet.trust_zone_hits {
        zones
            .entry(hit.zone)
            .or_default()
            .push((hit.path.as_str(), hit.is_auto_discovery_trap));
    }
    if !zones.is_empty() {
        lines.push(detail(Heading, 0, panel_text("quarantine.details.zones")));
        for (zone, paths) in zones {
            lines.push(detail(
                Plain,
                1,
                format!("{} ({})", zone_label(zone), paths.len()),
            ));
            for (path, trap) in paths {
                if trap {
                    let (line, separate) =
                        path_and_reason(path, panel_text("quarantine.details.trap"));
                    lines.push(detail(Caution, 2, line));
                    if let Some(separate) = separate {
                        lines.push(detail(Plain, 3, separate));
                    }
                } else {
                    lines.push(detail(Dim, 2, shown(path)));
                }
            }
        }
    }
    lines.push(detail(
        Heading,
        0,
        plural(
            "quarantine.details.files",
            sheet.changed_files.len() as u64,
            &[("count", &sheet.changed_files.len().to_string())],
        ),
    ));
    for file in &sheet.changed_files {
        let status = panel_text(match file.status {
            crate::quarantine::ChangeStatus::Added => "quarantine.status.added",
            crate::quarantine::ChangeStatus::Modified => "quarantine.status.modified",
            crate::quarantine::ChangeStatus::Deleted => "quarantine.status.deleted",
            crate::quarantine::ChangeStatus::Renamed => "quarantine.status.renamed",
        });
        let mut line = format!("{status}: {}", shown(&file.path));
        if let Some(old) = &file.old_path {
            line.push_str(&format!(" ← {}", shown(old)));
        }
        line.push_str(&format!(
            "  (+{} −{})",
            file.added_lines.len(),
            file.removed_lines
        ));
        for (present, key) in [
            (file.is_binary, "quarantine.anomaly.binary"),
            (file.is_symlink, "quarantine.anomaly.symlink"),
            (
                file.mode_changed_executable,
                "quarantine.anomaly.executable",
            ),
        ] {
            if present {
                line.push_str(&format!(" · {}", panel_text(key)));
            }
        }
        lines.push(detail(Plain, 1, line));
    }
    if !sheet.anomalies.is_empty() {
        lines.push(detail(
            Heading,
            0,
            plural(
                "quarantine.details.anomalies",
                sheet.anomalies.len() as u64,
                &[("count", &sheet.anomalies.len().to_string())],
            ),
        ));
        for anomaly in &sheet.anomalies {
            lines.push(detail(
                if is_unicode_anomaly(anomaly.kind)
                    || anomaly.kind == AnomalyKind::AgentAutoDiscoveryFile
                {
                    Caution
                } else {
                    Plain
                },
                1,
                format!(
                    "{}: {} ({}×)",
                    anomaly_label(anomaly.kind),
                    located(&anomaly.location, anomaly.line),
                    anomaly.occurrences
                ),
            ));
            if !anomaly.excerpt.is_empty() {
                lines.push(detail(Dim, 2, quoted(&anomaly.excerpt)));
            }
        }
    }
    if sheet.security_api_total_matches > 0 {
        lines.push(detail(
            Heading,
            0,
            plural(
                "quarantine.details.apis",
                sheet.security_api_total_matches as u64,
                &[("count", &sheet.security_api_total_matches.to_string())],
            ),
        ));
        for count in &sheet.security_api_counts {
            lines.push(detail(
                Plain,
                1,
                format!(
                    "{}: {} ({}×)",
                    api_label(count.category),
                    shown(&count.path),
                    count.total_matches
                ),
            ));
        }
    }
    if asset.is_some() {
        lines.push(detail(Heading, 0, panel_text("quarantine.asset.read_only")));
        lines.push(detail(
            Dim,
            1,
            panel_text("quarantine.asset.details.static"),
        ));
    }
    if let Some(log) = snapshot
        .and_then(|snapshot| snapshot.blocked_egress.as_ref())
        .filter(|log| log.blocked_count > 0)
    {
        lines.push(detail(
            Heading,
            0,
            plural(
                "quarantine.banner.egress",
                log.blocked_count,
                &[("count", &log.blocked_count.to_string())],
            ),
        ));
        for event in log.events.iter().rev() {
            lines.push(detail(
                Alarm,
                1,
                format!(
                    "{}:{} — {}",
                    shown(&event.host),
                    event.port,
                    shown(&event.reason)
                ),
            ));
        }
    }
    if let Some(summary) = snapshot.and_then(|snapshot| snapshot.review_summary.as_ref()) {
        if !summary.steering_findings.is_empty() {
            lines.push(detail(
                Heading,
                0,
                panel_text("quarantine.details.steering"),
            ));
            lines.push(detail(
                Dim,
                1,
                panel_text("quarantine.details.steering.decide"),
            ));
            for (kind, key) in [
                (
                    SteeringFindingKind::UnexpectedLocation,
                    "quarantine.details.steering.unexpected",
                ),
                (
                    SteeringFindingKind::InstructionFile,
                    "quarantine.details.steering.instructions",
                ),
            ] {
                let of_kind: Vec<_> = summary
                    .steering_findings
                    .iter()
                    .filter(|finding| finding.kind == kind)
                    .collect();
                if of_kind.is_empty() {
                    continue;
                }
                lines.push(detail(
                    if kind == SteeringFindingKind::UnexpectedLocation {
                        Alarm
                    } else {
                        Advisory
                    },
                    1,
                    panel_text(key),
                ));
                for finding in of_kind {
                    lines.push(detail(Plain, 2, located(&finding.location, finding.line)));
                    lines.push(detail(Plain, 3, quoted(&finding.quote)));
                    lines.push(detail(Dim, 3, shown(&finding.explanation)));
                }
            }
        }
        if let Some(coverage) = &summary.coverage {
            lines.push(detail(
                Heading,
                0,
                panel_text("quarantine.details.coverage"),
            ));
            lines.push(detail(
                if coverage.omitted_files.is_empty() {
                    Plain
                } else {
                    Caution
                },
                1,
                crate::ui::view::panels_localization::format(
                    "quarantine.details.covered",
                    &[
                        ("covered", &coverage.covered_files.to_string()),
                        ("total", &coverage.total_files.to_string()),
                    ],
                ),
            ));
            for path in &summary.omitted_files {
                lines.push(detail(Caution, 2, shown(path)));
            }
        }
    }
    lines
}

impl Mutator {
    pub(crate) fn shows_quarantine_card(&self) -> bool {
        !self.content_panel_open()
            && !self.multi_selection_shown()
            && self.active_entry().is_some_and(ChatEntry::is_quarantined)
    }

    pub(crate) fn quarantine_card(&self) -> Option<QuarantineCardLayout> {
        if !self.shows_quarantine_card() {
            return None;
        }
        let _appearance = self.card_appearance();
        let entry = self.active_entry()?;
        let view = self
            .quarantine_details
            .get(entry.identity())
            .copied()
            .unwrap_or_default();
        let key = QuarantineCardKey {
            identity: entry.identity().to_owned(),
            host_revision: entry.shared.host_revision,
            snapshot: entry.shared.quarantine.is_some(),
            listed: match &entry.chat.quarantine {
                QuarantineState::Absent => 0,
                QuarantineState::Unreadable => 1,
                QuarantineState::Quarantine(_) => 2,
            },
            expanded: view.expanded,
            sidebar: self.sidebar_width,
            width: self.width,
            sizes: (
                crate::themed_text(|typography| typography.plan.heading).to_bits(),
                crate::themed_text(|typography| typography.plan.text).to_bits(),
                crate::themed_text(|typography| typography.plan.detail).to_bits(),
            ),
            language: format!(
                "{:?}",
                seeddesk_locale::presentation::preferences().language
            ),
            approval: approval_request(entry)
                .and_then(|request| self.quarantine_approval(&request.bundle_id).cloned()),
        };
        let cached = self
            .quarantine_card_cache
            .borrow()
            .as_ref()
            .filter(|cache| cache.key == key)
            .map(|cache| (Rc::clone(&cache.model), Rc::clone(&cache.rows)));
        let (model, rows) = match cached {
            Some(cached) => cached,
            None => {
                let mut model = quarantine_card_model(entry, view)?;
                if let Some(approve) = self.quarantine_approve_model(entry) {
                    model.approve = Some(approve);
                }
                let names_room =
                    crate::quarantine_card_text_width(self.sidebar_width, self.width as i32);
                for banner in &mut model.banners {
                    if banner.names.is_empty() {
                        continue;
                    }
                    let names = crate::quarantine_fitting_names(
                        &self.font,
                        &banner.names,
                        names_room,
                        |more| {
                            plural(
                                "quarantine.asset.programs.more",
                                more as u64,
                                &[("count", &more.to_string())],
                            )
                        },
                    );
                    banner.in_full.insert(0, names);
                }
                let model = Rc::new(model);
                let room = crate::quarantine_card_text_room(self.sidebar_width, self.width as i32);
                let rows = Rc::new(quarantine_detail_rows(&self.font, &model.details, room));
                *self.quarantine_card_cache.borrow_mut() = Some(QuarantineCardCache {
                    key,
                    model: Rc::clone(&model),
                    rows: Rc::clone(&rows),
                });
                (model, rows)
            }
        };
        // No content panel is open here, so the column does not scroll.
        let top = self.raw_content_top_without_quarantine();
        let room = i32::try_from(self.content_page_height())
            .unwrap_or(i32::MAX)
            .saturating_sub(top);
        Some(quarantine_card_layout(
            &self.font,
            &model,
            &rows,
            self.sidebar_width,
            self.width as i32,
            top,
            room,
            view.scroll,
        ))
    }

    pub(crate) fn quarantine_band(&self) -> i32 {
        self.quarantine_card().map_or(0, |card| card.band)
    }

    pub(crate) fn toggle_quarantine_details(&mut self) {
        let Some(identity) = self
            .active_entry()
            .filter(|entry| entry.is_quarantined())
            .map(|entry| entry.identity().to_owned())
        else {
            return;
        };
        let view = self.quarantine_details.entry(identity).or_default();
        view.expanded = !view.expanded;
        view.scroll = 0;
        self.frames.invalidate();
    }

    pub(crate) fn scroll_quarantine_details(&mut self, rows: i32) {
        let Some(card) = self.quarantine_card() else {
            return;
        };
        let Some(identity) = self.active_entry().map(|entry| entry.identity().to_owned()) else {
            return;
        };
        let travel = card.detail_rows.saturating_sub(card.detail_visible);
        let view = self.quarantine_details.entry(identity).or_default();
        let next = (card.detail_first as i64 + i64::from(rows)).clamp(0, travel as i64);
        view.scroll = usize::try_from(next).unwrap_or(0);
        self.frames.invalidate();
    }

    /// Whether `position` is over the opened details, where the wheel
    /// scrolls them rather than the conversation.
    pub(crate) fn over_quarantine_details(&self, position: (f64, f64)) -> bool {
        self.quarantine_card()
            .and_then(|card| card.details)
            .is_some_and(|area| area.contains(position.0, position.1))
    }
}
